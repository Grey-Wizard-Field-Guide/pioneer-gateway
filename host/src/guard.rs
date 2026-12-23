//! Who may talk to the host. The socket drives agents (it starts sessions, answers permission
//! gates, sends prompts), so only this host's own page may open it:
//!
//! - **Host header:** every request must name this host. `127.0.0.1:<port>` and `localhost:<port>` always
//!   do. When the TCP peer is loopback (`127.0.0.1` / `::1`), literal loopback authorities on any valid
//!   port `1..=65535` (`127.0.0.1:<p>`, `localhost:<p>`, `[::1]:<p>`) are also accepted so local SSH
//!   port forwarding (`ssh -L 8799:127.0.0.1:8700`) works out of the box, while non-loopback `Host`
//!   headers remain strictly locked to configured port / exact `gateway.allowed_hosts` so DNS rebinding
//!   (`evil.com:8799`) is always refused. So does every name in the allowed hosts (`gateway.allowed_hosts`
//!   in `~/.pioneer/config`, or `PIONEER_CHAT_ALLOWED_HOSTS` for an instance; empty by default), exactly:
//!   `name:port`, lower case, a trailing dot dropped, the port required; no wildcards and no suffix
//!   matching, so a website's `<allowed name>.attacker.com` rebound here is refused. That is how a front
//!   proxy (one serving this host under another name, over https) is let in.
//! - **Reachable** ("Reachable from your other machines", `gateway.reachable`; it listens on every
//!   interface) fills the allowed hosts with this machine's own names, `<hostname>:<port>` and
//!   `<hostname>.local:<port>`, and takes, for this port, any IP address and the
//!   `<hostname>.<one label>.ts.net` name its private network gives it.
//! - **One authority per request:** more than one Host, or more than one Origin, is refused (400). A
//!   request whose target is in absolute form (`GET http://name:port/…`) must name the same host as its
//!   Host header (else 400); that one name is what is checked, and what the socket's Origin must match.
//! - **Origin:** auth, settings, and socket upgrades from a browser must come from the page this host
//!   served under the exact same `(host, port)` (`http://` or `https://`), with `Sec-Fetch-Site` not
//!   `cross-site`. Another website or another port's page is refused.
//! - **Zero-cookie short-lived tickets:** Gateway emits no `Set-Cookie` headers anywhere so loopback
//!   cookies can never leak across localhost ports. Same-origin pages mint single-use 30 s `/ws` tickets
//!   (`POST /auth/ws-ticket`) bound to `(host, origin)` and load read-only subresources (`/files/*`,
//!   `/folder-files/*`, `/images/*`, `/visualize/*`, `/web-media`, `/lab/*`) with short-lived HMAC-signed
//!   read-only asset/media tokens.
//! - **Sandboxed subresources:** Agent-made files, previews, and lab pages are sent with
//!   `Content-Security-Policy: sandbox allow-scripts` (or `sandbox` for images and `/web-media`),
//!   `Referrer-Policy: no-referrer`, and `X-Content-Type-Options: nosniff`. Without `allow-same-origin`
//!   they run in an opaque origin, so they cannot reach the socket or other local ports.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::http::{HeaderMap, StatusCode, Uri, header};
use sha2::{Digest, Sha256};

/// Lifetime of a single-use WebSocket ticket minted by `POST /auth/ws-ticket`.
pub const WS_TICKET_TTL_SECS: u64 = 30;
/// Maximum number of live unconsumed WebSocket tickets retained in memory.
pub const WS_TICKET_MAX_ENTRIES: usize = 256;
/// Default lifetime of a short-lived read-only asset token (5 minutes).
pub const ASSET_TOKEN_TTL_SECS: u64 = 300;
/// Upper bound on accepted `exp` in a read-only asset token (rejects far-future timestamps).
pub const ASSET_TOKEN_MAX_TTL_SECS: u64 = 360;

/// One single-use WebSocket ticket bound to an exact canonical `(host, origin)` pair.
#[derive(Debug, Clone)]
struct WsTicket {
    host: String,
    origin: String,
    expires_at: Instant,
}

/// What this host accepts, made once at launch.
#[derive(Debug, Clone)]
pub struct Guard {
    pub port: u16,
    pub secret: String,
    /// Opt-in independent secret for non-browser native `/ws` clients (`<state>/ws-key`).
    /// Deliberately distinct from `secret`: never accepted by `check_secret()` (`/settings/*`)
    /// and never accepted when an `Origin` header is present.
    pub ws_secret: Option<String>,
    /// Bounded table of single-use 30 s WebSocket tickets.
    ws_tickets: Arc<Mutex<HashMap<String, WsTicket>>>,
    /// Listening on every interface (`gateway.reachable`): any IP address with the port counts too.
    pub reachable: bool,
    /// This machine's host name (lower case), for a reachable host.
    pub hostname: String,
    /// The allowed hosts, each `name:port` as [`host_entry`] writes it; a reachable host's own names included.
    pub allowed: Vec<String>,
}

/// Port-locked opaque-origin CSP for `/files/…`, `/folder-files/…`, `/visualize/…`, and `/lab/…`
/// bound to an explicit validated authority (`host:port`, e.g. `127.0.0.1:8700` or `localhost:8799`).
pub fn files_csp_for_authority(authority: &str) -> String {
    format!(
        "sandbox allow-scripts; default-src http://{authority} data: blob: 'unsafe-inline'; connect-src http://{authority}; form-action 'none'"
    )
}

/// Port-locked opaque-origin CSP for `/files/…`, `/folder-files/…`, `/visualize/…`, and `/lab/…`.
/// Uses explicit `http://127.0.0.1:<port>` (not `'self'`) so relative lab/preview assets work inside
/// the opaque sandboxed origin while blocking external network exfiltration and cross-port fetches.
pub fn files_csp(port: u16) -> String {
    files_csp_for_authority(&format!("127.0.0.1:{port}"))
}
/// The stricter opaque-origin policy for non-scripted subresources (`/images/…`, `/web-media`).
pub const STRICT_SANDBOX_CSP: &str = "sandbox";

/// One allowed host, or a Host header, as compared (`wire::host_entry`: one rule for the guard, the
/// bootstrap file and Settings).
pub use wire::host_entry;

/// True iff a canonical `host_entry` (`name:port`, port already validated `1..=65535`) is a literal
/// loopback address (`127.0.0.1`, `localhost`, or `[::1]`).
pub fn is_loopback_host_entry(entry: &str) -> bool {
    let Some((name, _port)) = entry.rsplit_once(':') else {
        return false;
    };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

impl Guard {
    /// A fresh secret from the system's random source.
    pub fn new(port: u16) -> Self {
        Self::listening(port, false, &[])
    }

    /// Port-locked opaque-origin CSP bound to this host's listening port.
    pub fn files_csp(&self) -> String {
        files_csp(self.port)
    }

    /// Port-locked opaque-origin CSP bound to the request's validated `Host` authority (supporting
    /// forwarded loopback ports like `localhost:8799` cleanly while keeping exact `(host, port)` locking).
    pub fn files_csp_for_headers(&self, headers: &HeaderMap) -> String {
        if let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
            && let Some(entry) = host_entry(raw)
        {
            return files_csp_for_authority(&entry);
        }
        files_csp(self.port)
    }

    /// For a host listening on every interface when `reachable`, taking the `allowed` hosts as well
    /// (entries that aren't `name:port` are left out; the bootstrap file refuses them before this).
    pub fn listening(port: u16, reachable: bool, allowed: &[String]) -> Self {
        let secret = random_hex_secret();
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_ascii_lowercase();
        Self::with(port, secret, reachable, hostname, allowed)
    }

    /// The guard for these settings: the allowed hosts read, a reachable host's own names added to them.
    pub fn with(port: u16, secret: String, reachable: bool, hostname: String, allowed: &[String]) -> Self {
        let mut list: Vec<String> = allowed.iter().filter_map(|h| host_entry(h)).collect();
        if reachable && !hostname.is_empty() {
            list.extend([format!("{hostname}:{port}"), format!("{hostname}.local:{port}")].iter().filter_map(|h| host_entry(h)));
        }
        list.dedup();
        Self {
            port,
            secret,
            ws_secret: None,
            ws_tickets: Arc::new(Mutex::new(HashMap::new())),
            reachable,
            hostname,
            allowed: list,
        }
    }

    /// Mint a short-lived read-only asset token (`v1.<unix_exp>.<64-hex-hmac>`), bound to `(port, exp)`
    /// with per-launch `secret` and purpose tag `"pioneer-asset:v1"`. Never accepted on `/ws`,
    /// `/settings*`, `/auth/*`, or `/_diag/*`.
    pub fn mint_asset_token(&self) -> (String, u64) {
        let exp = now_unix_secs().saturating_add(ASSET_TOKEN_TTL_SECS);
        (self.sign_asset_token_at(exp), exp)
    }

    /// Sign a read-only asset token for an explicit Unix timestamp `exp` (helper for minting & tests).
    pub fn sign_asset_token_at(&self, exp: u64) -> String {
        let msg = format!("pioneer-asset:v1:{}:{exp}", self.port);
        let sig = encode_hex(&hmac_sha256(self.secret.as_bytes(), msg.as_bytes()));
        format!("v1.{exp}.{sig}")
    }

    /// Verify a read-only asset token (`v1.<unix_exp>.<64-hex-hmac>`), rejecting expired or far-future
    /// timestamps (`exp < now || exp > now + ASSET_TOKEN_MAX_TTL_SECS`) and mismatched ports/signatures.
    pub fn verify_asset_token(&self, token: &str) -> bool {
        self.verify_purpose_token("pioneer-asset:v1", token)
    }

    /// Mint a dedicated short-lived `/web-media` token (`v1.<unix_exp>.<64-hex-hmac>`) bound to
    /// `(port, exp)` with distinct purpose tag `"pioneer-media:v1"`. Never handed to `/files/*`
    /// sandboxed previews, and never accepted on `/files/*`, `/ws`, `/settings*`, or `/auth/*`.
    pub fn mint_media_token(&self) -> (String, u64) {
        let exp = now_unix_secs().saturating_add(ASSET_TOKEN_TTL_SECS);
        (self.sign_media_token_at(exp), exp)
    }

    /// Sign a `/web-media` token for an explicit Unix timestamp `exp` (helper for minting & tests).
    pub fn sign_media_token_at(&self, exp: u64) -> String {
        let msg = format!("pioneer-media:v1:{}:{exp}", self.port);
        let sig = encode_hex(&hmac_sha256(self.secret.as_bytes(), msg.as_bytes()));
        format!("v1.{exp}.{sig}")
    }

    /// Verify a dedicated `/web-media` token (`"pioneer-media:v1"`). Rejects standard `asset_token`s.
    pub fn verify_media_token(&self, token: &str) -> bool {
        self.verify_purpose_token("pioneer-media:v1", token)
    }

    fn verify_purpose_token(&self, purpose: &str, token: &str) -> bool {
        if self.secret.is_empty() {
            return false;
        }
        let mut parts = token.split('.');
        let (Some(ver), Some(exp_str), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        if ver != "v1" || exp_str.is_empty() || !exp_str.bytes().all(|b| b.is_ascii_digit()) || !is_lower_hex(sig, 64) {
            return false;
        }
        let Ok(exp) = exp_str.parse::<u64>() else {
            return false;
        };
        let now = now_unix_secs();
        if exp < now || exp > now.saturating_add(ASSET_TOKEN_MAX_TTL_SECS) {
            return false;
        }
        let msg = format!("{purpose}:{}:{exp}", self.port);
        let expected = encode_hex(&hmac_sha256(self.secret.as_bytes(), msg.as_bytes()));
        constant_eq(sig.as_bytes(), expected.as_bytes())
    }

    /// Enable or disable an independent random secret for non-browser native `/ws` clients (`<state>/ws-key`).
    pub fn with_native_ws_token(mut self, enabled: bool) -> Self {
        self.ws_secret = if enabled { Some(random_hex_secret()) } else { None };
        self
    }

    /// Set an explicit independent native `/ws` secret (for tests).
    pub fn with_ws_secret(mut self, ws_secret: Option<String>) -> Self {
        self.ws_secret = ws_secret;
        self
    }

    /// Canonicalize a `Host` authority for exact ticket binding.
    fn canonical_host(host: &str) -> String {
        host_entry(host).unwrap_or_else(|| host.trim().to_ascii_lowercase())
    }

    /// Canonicalize an `Origin` (`http://name:port` or `https://name:port`) for exact ticket binding.
    fn canonical_origin(origin: &str) -> String {
        if let Some(rest) = origin.strip_prefix("http://") {
            format!("http://{}", Self::canonical_host(rest))
        } else if let Some(rest) = origin.strip_prefix("https://") {
            format!("https://{}", Self::canonical_host(rest))
        } else {
            origin.trim().to_ascii_lowercase()
        }
    }

    /// Mint a single-use 30 s WebSocket ticket bound to `(host, origin)`.
    pub fn mint_ws_ticket(&self, host: &str, origin: &str) -> String {
        self.mint_ws_ticket_with_ttl(host, origin, Duration::from_secs(WS_TICKET_TTL_SECS))
    }

    fn mint_ws_ticket_with_ttl(&self, host: &str, origin: &str, ttl: Duration) -> String {
        let now = Instant::now();
        let mut map = self.ws_tickets.lock().unwrap();
        map.retain(|_, t| now < t.expires_at);
        while map.len() >= WS_TICKET_MAX_ENTRIES {
            let oldest = map
                .iter()
                .min_by_key(|(_, t)| t.expires_at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    map.remove(&k);
                }
                None => break,
            }
        }
        let ticket = random_hex_secret();
        map.insert(
            ticket.clone(),
            WsTicket {
                host: Self::canonical_host(host),
                origin: Self::canonical_origin(origin),
                expires_at: now + ttl,
            },
        );
        ticket
    }

    /// Consume a single-use WebSocket ticket, succeeding only if unexpired and bound to `(host, origin)`.
    pub fn consume_ws_ticket(&self, ticket: &str, host: &str, origin: &str) -> bool {
        if !is_lower_hex(ticket, 64) {
            return false;
        }
        let now = Instant::now();
        let mut map = self.ws_tickets.lock().unwrap();
        map.retain(|_, t| now < t.expires_at);
        let Some(entry) = map.remove(ticket) else {
            return false;
        };
        now < entry.expires_at
            && entry.host == Self::canonical_host(host)
            && entry.origin == Self::canonical_origin(origin)
    }

    /// One of the two names on this machine itself, which every host answers to.
    fn local(&self, host: &str) -> bool {
        host == format!("127.0.0.1:{}", self.port) || host == format!("localhost:{}", self.port)
    }

    /// Whether two host authorities refer to the exact same canonical `(host, port)`.
    fn same_host(a: &str, b: &str) -> bool {
        a == b || host_entry(a).is_some_and(|x| host_entry(b).is_some_and(|y| x == y))
    }

    /// A Host header (`name:port`) that names this host (optionally allowing any-port literal loopback
    /// authorities when `peer_is_loopback` is true, for local SSH port forwarding).
    pub fn names_this_host_for_peer(&self, host: &str, peer_is_loopback: bool) -> bool {
        if self.local(host) {
            return true;
        }
        let Some(entry) = host_entry(host) else { return false };
        if self.local(&entry) || self.allowed.contains(&entry) {
            return true;
        }
        if peer_is_loopback && is_loopback_host_entry(&entry) {
            return true;
        }
        if !self.reachable {
            return false;
        }
        // Reachable: for this port, any IP address, and the private network's name for this machine.
        let Some(name) = entry.strip_suffix(&format!(":{}", self.port)) else { return false };
        if name.parse::<std::net::Ipv4Addr>().is_ok() || name.starts_with('[') {
            return true;
        }
        // Exactly `<hostname>.<one label>.ts.net`, never an arbitrary suffix.
        !self.hostname.is_empty()
            && name
                .strip_prefix(self.hostname.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
                .and_then(|r| r.strip_suffix(".ts.net"))
                .is_some_and(|label| !label.is_empty() && !label.contains('.'))
    }

    /// A Host header (`name:port`) that names this host (non-loopback peer rules).
    pub fn names_this_host(&self, host: &str) -> bool {
        self.names_this_host_for_peer(host, false)
    }

    /// The name an Origin (`http://name:port` or `https://name:port`) carries, when it is this host's own page.
    fn origin_host_for_peer<'a>(&self, origin: &'a str, peer_is_loopback: bool) -> Option<&'a str> {
        let h = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"))?;
        self.names_this_host_for_peer(h, peer_is_loopback).then_some(h)
    }

    /// A request's Origin is this host's own page (taking loopback peer forwarding into account).
    pub fn own_origin_for_peer(&self, origin: &str, peer_is_loopback: bool) -> bool {
        self.origin_host_for_peer(origin, peer_is_loopback).is_some()
    }

    /// A request's Origin is this host's own page.
    pub fn own_origin(&self, origin: &str) -> bool {
        self.own_origin_for_peer(origin, false)
    }

    /// Reject explicit cross-site Fetch metadata (`Sec-Fetch-Site: cross-site`).
    fn check_sec_fetch_site(headers: &HeaderMap) -> Result<(), StatusCode> {
        for v in headers.get_all("sec-fetch-site").iter() {
            let Ok(s) = v.to_str() else {
                return Err(StatusCode::FORBIDDEN);
            };
            if s.eq_ignore_ascii_case("cross-site") {
                return Err(StatusCode::FORBIDDEN);
            }
        }
        Ok(())
    }

    /// Strict same-origin check for browser auth endpoints (`POST /auth/*`):
    /// requires valid `Host` for this peer, explicit exact `(host, port)` `Origin` (never missing),
    /// and rejects `Sec-Fetch-Site: cross-site`. Returns canonical `(host, origin)` on success.
    pub fn check_same_origin_post_for_peer(&self, uri: &Uri, headers: &HeaderMap, peer_is_loopback: bool) -> Result<(String, String), StatusCode> {
        self.check_request_for_peer(uri, headers, peer_is_loopback)?;
        Self::check_sec_fetch_site(headers)?;
        let host = Self::authority(uri, headers)?;
        let Some(origin) = Self::one_origin(headers)? else {
            return Err(StatusCode::FORBIDDEN);
        };
        if !self.origin_host_for_peer(origin, peer_is_loopback).is_some_and(|o| Self::same_host(o, host)) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok((Self::canonical_host(host), Self::canonical_origin(origin)))
    }

    pub fn check_same_origin_post(&self, uri: &Uri, headers: &HeaderMap) -> Result<(String, String), StatusCode> {
        self.check_same_origin_post_for_peer(uri, headers, false)
    }

    /// Authorization check for all `/settings*` routes:
    /// - No `Origin` (local CLI / menu / curl): requires `Authorization: Bearer <settings-key>`.
    /// - Present `Origin` (Browser Editor Settings UI): requires valid `Host` for this peer, exact
    ///   same-origin `(host, port)` `Origin`, and non-cross-site `Sec-Fetch-Site`.
    /// Zero cookie fallback.
    pub fn check_settings_auth_for_peer(&self, uri: &Uri, headers: &HeaderMap, peer_is_loopback: bool) -> Result<(), (StatusCode, &'static str, String)> {
        let origin = Self::one_origin(headers)
            .map_err(|_| (StatusCode::BAD_REQUEST, "bad_request", "more than one Origin".to_owned()))?;
        if Self::check_sec_fetch_site(headers).is_err() {
            return Err((StatusCode::FORBIDDEN, "forbidden", "cross-site settings request refused".to_owned()));
        }
        match origin {
            None => {
                if self.check_secret(headers) {
                    Ok(())
                } else {
                    Err((
                        StatusCode::UNAUTHORIZED,
                        "unauthorized",
                        "settings access requires Authorization: Bearer <settings-key>".to_owned(),
                    ))
                }
            }
            Some(o) => {
                let host = Self::authority(uri, headers)
                    .map_err(|_| (StatusCode::BAD_REQUEST, "bad_request", "invalid Host header".to_owned()))?;
                if !self.origin_host_for_peer(o, peer_is_loopback).is_some_and(|oh| Self::same_host(oh, host)) {
                    return Err((StatusCode::FORBIDDEN, "forbidden", format!("request from {o} is refused")));
                }
                Ok(())
            }
        }
    }

    pub fn check_settings_auth(&self, uri: &Uri, headers: &HeaderMap) -> Result<(), (StatusCode, &'static str, String)> {
        self.check_settings_auth_for_peer(uri, headers, false)
    }

    /// Local service authentication: carries this launch's secret as `Authorization: Bearer <secret>`
    /// (read from `<state>/settings-key`). Zero cookie fallback.
    pub fn check_secret(&self, headers: &HeaderMap) -> bool {
        !self.secret.is_empty()
            && headers
                .get_all(header::AUTHORIZATION)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .filter_map(|v| v.strip_prefix("Bearer "))
                .any(|t| constant_eq(t.trim().as_bytes(), self.secret.as_bytes()))
    }

    /// The secret written for the menu: `<state>/settings-key`, owner-only (0600), rewritten at each start.
    pub fn write_key(&self, state_dir: &std::path::Path) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let file = state_dir.join("settings-key");
        let _ = std::fs::remove_file(&file);
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", self.secret);
            }
            Err(e) => eprintln!("settings: could not write {}: {e}", file.display()),
        }
    }

    /// The opt-in native `/ws` secret: `<state>/ws-key`, owner-only (0600), rewritten at each start when
    /// enabled; removed when disabled so no stale key remains on disk.
    pub fn write_ws_key(&self, state_dir: &std::path::Path) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let file = state_dir.join("ws-key");
        let _ = std::fs::remove_file(&file);
        let Some(ws_sec) = self.ws_secret.as_deref() else { return };
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file) {
            Ok(mut f) => {
                let _ = writeln!(f, "{ws_sec}");
            }
            Err(e) => eprintln!("ws-key: could not write {}: {e}", file.display()),
        }
    }

    /// The request's Origin, when it carries one; more than one is refused (`Err`, 400).
    pub fn one_origin(headers: &HeaderMap) -> Result<Option<&str>, StatusCode> {
        let mut all = headers.get_all(header::ORIGIN).iter();
        let first = all.next();
        if all.next().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(first.map(|o| o.to_str().unwrap_or("")))
    }

    /// The one name a request is for: its Host header, which must be the only one, and which an
    /// absolute-form target (`GET http://name:port/…`) must agree with. 400 when they are ambiguous.
    pub fn authority<'a>(uri: &Uri, headers: &'a HeaderMap) -> Result<&'a str, StatusCode> {
        let mut all = headers.get_all(header::HOST).iter();
        let first = all.next();
        if all.next().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let host = first.map(|h| h.to_str().unwrap_or("")).unwrap_or("");
        if let Some(target) = uri.authority().map(|a| a.as_str()) {
            let same = target == host || host_entry(target).is_some_and(|t| host_entry(host).is_some_and(|h| t == h));
            if !same {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        Ok(host)
    }

    /// Any request: one Host, agreeing with an absolute-form target, naming this host; at most one Origin.
    pub fn check_request_for_peer(&self, uri: &Uri, headers: &HeaderMap, peer_is_loopback: bool) -> Result<(), StatusCode> {
        let host = Self::authority(uri, headers)?;
        Self::one_origin(headers)?;
        if self.names_this_host_for_peer(host, peer_is_loopback) { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
    }

    pub fn check_request(&self, uri: &Uri, headers: &HeaderMap) -> Result<(), StatusCode> {
        self.check_request_for_peer(uri, headers, false)
    }

    /// Any request in origin form (a path only): the Host header must name this host.
    pub fn check_host(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        self.check_request(&Uri::from_static("/"), headers)
    }

    /// The socket's upgrade in origin form.
    pub fn check_socket(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        self.check_socket_at(&Uri::from_static("/ws"), headers)
    }

    /// The socket's upgrade: this host, and either:
    /// - a browser request (`Origin` present): its own origin for the request's one authority exactly,
    ///   and a valid single-use `ticket=<64-hex>` query parameter bound to `(host, origin)`;
    /// - a non-browser native request (`Origin` completely absent): allowed ONLY when `ws_secret` is
    ///   configured and `Authorization: Bearer <ws_secret>` matches via constant-time comparison.
    pub fn check_socket_at_for_peer(&self, uri: &Uri, headers: &HeaderMap, peer_is_loopback: bool) -> Result<(), StatusCode> {
        self.check_request_for_peer(uri, headers, peer_is_loopback)?;
        let host = Self::authority(uri, headers)?;
        let origin = Self::one_origin(headers)?;
        match origin {
            None => {
                let Some(ws_sec) = self.ws_secret.as_deref().filter(|s| !s.is_empty()) else {
                    return Err(StatusCode::FORBIDDEN);
                };
                let bearer = headers
                    .get_all(header::AUTHORIZATION)
                    .iter()
                    .filter_map(|v| v.to_str().ok())
                    .filter_map(|v| v.strip_prefix("Bearer "))
                    .any(|t| constant_eq(t.trim().as_bytes(), ws_sec.as_bytes()));
                if bearer { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
            }
            Some(origin) => {
                Self::check_sec_fetch_site(headers)?;
                if !self.origin_host_for_peer(origin, peer_is_loopback).is_some_and(|o| Self::same_host(o, host)) {
                    return Err(StatusCode::FORBIDDEN);
                }
                let Some(ticket) = query_param(uri, "ticket") else {
                    return Err(StatusCode::FORBIDDEN);
                };
                if self.consume_ws_ticket(ticket, host, origin) {
                    Ok(())
                } else {
                    Err(StatusCode::FORBIDDEN)
                }
            }
        }
    }

    pub fn check_socket_at(&self, uri: &Uri, headers: &HeaderMap) -> Result<(), StatusCode> {
        self.check_socket_at_for_peer(uri, headers, false)
    }
}

fn query_param<'a>(uri: &'a Uri, key: &str) -> Option<&'a str> {
    let q = uri.query()?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Fill `buf` from `/dev/urandom`, failing closed (panicking) if the OS CSPRNG cannot be read.
fn fill_random(buf: &mut [u8]) {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom").expect("open /dev/urandom for cryptographic randomness");
    f.read_exact(buf).expect("read /dev/urandom for cryptographic randomness");
}

fn random_bytes_32() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes);
    bytes
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Standard RFC 2104 HMAC-SHA256 over `sha2::Sha256`.
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// 32 random bytes from `/dev/urandom`, hex-encoded (64 chars).
fn random_hex_secret() -> String {
    encode_hex(&random_bytes_32())
}

/// Compare without stopping at the first difference.
fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(host: &str, origin: Option<&str>, auth: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        if let Some(a) = auth {
            h.insert(header::AUTHORIZATION, HeaderValue::from_str(a).unwrap());
        }
        h
    }

    fn ws_uri_with_ticket(g: &Guard, host: &str, origin: &str) -> Uri {
        let t = g.mint_ws_ticket(host, origin);
        format!("/ws?window=w&ticket={t}").parse().unwrap()
    }

    #[test]
    fn only_this_hosts_page_with_single_use_ticket_opens_the_socket() {
        let g = Guard::with(8700, "s3cret".into(), false, "workbox".into(), &[]);
        let u1 = ws_uri_with_ticket(&g, "127.0.0.1:8700", "http://127.0.0.1:8700");
        assert_eq!(g.check_socket_at(&u1, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Ok(()));
        // Ticket is strictly single-use: replaying it is refused.
        assert_eq!(g.check_socket_at(&u1, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Err(StatusCode::FORBIDDEN));

        let u2 = ws_uri_with_ticket(&g, "localhost:8700", "http://localhost:8700");
        assert_eq!(g.check_socket_at(&u2, &headers("localhost:8700", Some("http://localhost:8700"), None)), Ok(()));

        // Ticket bound to one origin/host cannot be used from another website, port, or opaque origin.
        let u_other = ws_uri_with_ticket(&g, "127.0.0.1:8700", "http://127.0.0.1:8700");
        assert_eq!(g.check_socket_at(&u_other, &headers("127.0.0.1:8700", Some("https://evil.example"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket_at(&u_other, &headers("127.0.0.1:8700", Some("null"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket_at(&u_other, &headers("127.0.0.1:8700", None, None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket_at(&u_other, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8702"), None)), Err(StatusCode::FORBIDDEN));
        // Mismatched host/origin pair for an existing ticket (localhost vs 127.0.0.1) is refused.
        assert_eq!(g.check_socket_at(&u_other, &headers("127.0.0.1:8700", Some("http://localhost:8700"), None)), Err(StatusCode::FORBIDDEN));

        // Missing or wrong ticket is refused; asset_token and cookies are never accepted on /ws.
        assert_eq!(g.check_socket(&headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Err(StatusCode::FORBIDDEN));
        let (at, _) = g.mint_asset_token();
        let u_asset: Uri = format!("/ws?ticket={at}").parse().unwrap();
        assert_eq!(g.check_socket_at(&u_asset, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Err(StatusCode::FORBIDDEN));
        let mut with_cookie = headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None);
        with_cookie.insert(header::COOKIE, HeaderValue::from_static("pioneer_chat_8700=s3cret"));
        assert_eq!(g.check_socket(&with_cookie), Err(StatusCode::FORBIDDEN));

        // Expired ticket is refused.
        let expired = g.mint_ws_ticket_with_ttl("127.0.0.1:8700", "http://127.0.0.1:8700", Duration::from_secs(0));
        let u_exp: Uri = format!("/ws?ticket={expired}").parse().unwrap();
        assert_eq!(g.check_socket_at(&u_exp, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Err(StatusCode::FORBIDDEN));

        // DNS rebinding: a name that resolves here but is not this host.
        assert_eq!(g.check_host(&headers("evil.example:8700", None, None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket(&headers("evil.example:8700", Some("http://evil.example:8700"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_host(&headers("127.0.0.1:8700", None, None)), Ok(()));
    }

    #[test]
    fn ws_ticket_table_is_bounded() {
        let g = Guard::new(8700);
        for _ in 0..(WS_TICKET_MAX_ENTRIES + 40) {
            let _ = g.mint_ws_ticket("127.0.0.1:8700", "http://127.0.0.1:8700");
        }
        assert!(g.ws_tickets.lock().unwrap().len() <= WS_TICKET_MAX_ENTRIES);
    }

    #[test]
    fn a_reachable_host_takes_its_own_names_only() {
        let local = Guard::with(8700, "s3cret".into(), false, "workbox".into(), &[]);
        let g = Guard::with(8700, "s3cret".into(), true, "workbox".into(), &[]);
        for h in ["127.0.0.1:8700", "localhost:8700", "100.64.0.2:8700", "[fd7a::1]:8700", "workbox:8700", "WorkBox.local:8700", "workbox.tail000000.ts.net:8700"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Ok(()), "{h}");
            let orig = format!("http://{h}");
            let u = ws_uri_with_ticket(&g, h, &orig);
            assert_eq!(g.check_socket_at(&u, &headers(h, Some(&orig), None)), Ok(()), "{h}");
        }
        // Private to this machine: only the two local names.
        for h in ["100.64.0.2:8700", "workbox:8700"] {
            assert_eq!(local.check_host(&headers(h, None, None)), Err(StatusCode::FORBIDDEN), "{h}");
        }
        assert_eq!(g.check_host(&headers("workbox.local.:8700", None, None)), Ok(()));
        // A website's name rebound here, another port, another machine's name.
        for h in ["evil.example:8700", "100.64.0.2:8701", "othermachine:8700", "workboxx:8700", "workbox.attacker.com:8700",
                  "workbox.ts.net.attacker.com:8700", "workbox.a.b.ts.net:8700", "workbox.ts.net:8700", "workbox.local.attacker.com:8700"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Err(StatusCode::FORBIDDEN), "{h}");
        }
        // The socket only from the page served under the same name, with its ticket.
        let u = ws_uri_with_ticket(&g, "100.64.0.2:8700", "http://100.64.0.2:8700");
        assert_eq!(g.check_socket_at(&u, &headers("100.64.0.2:8700", Some("http://workbox:8700"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket_at(&u, &headers("100.64.0.2:8700", Some("https://evil.example"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket(&headers("100.64.0.2:8700", Some("http://100.64.0.2:8700"), None)), Err(StatusCode::FORBIDDEN));
        assert!(g.own_origin("http://workbox:8700") && !g.own_origin("http://evil.example:8700") && !local.own_origin("http://workbox:8700"));
    }

    #[test]
    fn an_allowed_host_is_taken_exactly() {
        let allowed = vec!["Chat.Example.org.:8700".to_string(), "box.lan:9443".to_string()];
        let g = Guard::with(8700, "s3cret".into(), false, "workbox".into(), &allowed);
        for h in ["chat.example.org:8700", "CHAT.example.ORG:8700", "chat.example.org.:8700", "box.lan:9443"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Ok(()), "{h}");
            for scheme in ["https", "http"] {
                let orig = format!("{scheme}://{h}");
                let u = ws_uri_with_ticket(&g, h, &orig);
                assert_eq!(g.check_socket_at(&u, &headers(h, Some(&orig), None)), Ok(()), "{orig}");
            }
            assert!(g.own_origin(&format!("https://{h}")), "{h}");
        }
        // Without a ticket: refused.
        assert_eq!(g.check_socket(&headers("chat.example.org:8700", Some("https://chat.example.org:8700"), None)), Err(StatusCode::FORBIDDEN));
        // Look-alikes: refused.
        for h in ["chat.example.org.attacker.com:8700", "chat.example.org:8702", "chat.example.org", "chat.example.org:",
                  "x.chat.example.org:8700", "example.org:8700", "chat.example.org:8700.attacker.com", "box.lan:8700",
                  "chat.example.org:08700x", "100.64.0.2:8700", "workbox:8700", "[::1]:8700", "*.example.org:8700", ""] {
            assert_eq!(g.check_host(&headers(h, None, None)), Err(StatusCode::FORBIDDEN), "{h}");
        }
        for o in ["https://box.lan:9443", "http://127.0.0.1:8700", "https://chat.example.org.attacker.com:8700", "https://chat.example.org", "null", "chat.example.org:8700", "wss://chat.example.org:8700"] {
            let u = ws_uri_with_ticket(&g, "chat.example.org:8700", "https://chat.example.org:8700");
            assert_eq!(g.check_socket_at(&u, &headers("chat.example.org:8700", Some(o), None)), Err(StatusCode::FORBIDDEN), "{o}");
        }
        assert!(!g.own_origin("https://evil.example") && !g.own_origin("ftp://chat.example.org:8700"));
    }

    #[test]
    fn wildcards_and_entries_without_a_port_are_never_taken() {
        for bad in ["*.example.org:8700", "*:8700", "chat.example.org", "chat.example.org:", "chat.example.org:0", "chat.example.org:70000",
                    ".example.org:8700", "chat..example.org:8700", "chat.example.org:83a7", "chat example.org:8700", "[nothex]:8700", "http://chat.example.org:8700"] {
            assert_eq!(host_entry(bad), None, "{bad}");
        }
        assert_eq!(host_entry(" Chat.Example.ORG.:8700 ").as_deref(), Some("chat.example.org:8700"));
        assert_eq!(host_entry("[FD7A::1]:8700").as_deref(), Some("[fd7a::1]:8700"));
        let g = Guard::with(8700, "s3cret".into(), false, String::new(), &["*.example.org:8700".into(), "example.org".into(), ".example.org:8700".into()]);
        assert!(g.allowed.is_empty());
        for h in ["a.example.org:8700", "example.org:8700", "*.example.org:8700"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Err(StatusCode::FORBIDDEN), "{h}");
        }
    }

    #[test]
    fn an_empty_list_is_todays_guard() {
        let g = Guard::with(8700, "s3cret".into(), false, "workbox".into(), &[]);
        assert!(g.allowed.is_empty());
        for h in ["127.0.0.1:8700", "localhost:8700", "LocalHost:8700"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Ok(()), "{h}");
        }
        for h in ["127.0.0.1:8702", "workbox:8700", "workbox.local:8700", "100.64.0.2:8700", "workbox.tail000000.ts.net:8700"] {
            assert_eq!(g.check_host(&headers(h, None, None)), Err(StatusCode::FORBIDDEN), "{h}");
        }
        let r = Guard::with(8700, "s3cret".into(), true, "workbox".into(), &[]);
        assert_eq!(r.allowed, vec!["workbox:8700".to_string(), "workbox.local:8700".to_string()]);
        let both = Guard::with(8700, "s3cret".into(), true, "workbox".into(), &["chat.example.org:8700".into()]);
        for h in ["workbox:8700", "chat.example.org:8700", "10.0.0.2:8700"] {
            assert_eq!(both.check_host(&headers(h, None, None)), Ok(()), "{h}");
        }
    }

    /// Headers given in order, duplicates kept.
    fn raw(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(k.clone(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn a_request_is_for_one_host_only() {
        let g = Guard::with(8482, "s3cret".into(), false, String::new(), &["chat.allowed.test:8482".into()]);
        let (h, o) = (header::HOST, header::ORIGIN);
        let (good, evil) = ("chat.allowed.test:8482", "evil.test:8482");
        let (good_o, evil_o) = ("https://chat.allowed.test:8482", "https://evil.test:8482");
        let root = Uri::from_static("/");
        let t = g.mint_ws_ticket(good, good_o);
        let ws: Uri = format!("/ws?window=w&ticket={t}").parse().unwrap();
        // Duplicate Host, either order: 400.
        for pair in [[good, evil], [evil, good], [good, good]] {
            let hd = raw(&[(h.clone(), pair[0]), (h.clone(), pair[1])]);
            assert_eq!(g.check_request(&root, &hd), Err(StatusCode::BAD_REQUEST), "{pair:?}");
            let hd = raw(&[(h.clone(), pair[0]), (h.clone(), pair[1]), (o.clone(), good_o)]);
            assert_eq!(g.check_socket_at(&ws, &hd), Err(StatusCode::BAD_REQUEST), "{pair:?}");
        }
        // Duplicate Origin, either order: 400.
        for pair in [[good_o, evil_o], [evil_o, good_o], [good_o, good_o]] {
            let hd = raw(&[(h.clone(), good), (o.clone(), pair[0]), (o.clone(), pair[1])]);
            assert_eq!(g.check_request(&root, &hd), Err(StatusCode::BAD_REQUEST), "{pair:?}");
            assert_eq!(g.check_socket_at(&ws, &hd), Err(StatusCode::BAD_REQUEST), "{pair:?}");
            assert_eq!(Guard::one_origin(&hd), Err(StatusCode::BAD_REQUEST));
        }
        // Absolute-form target: matching Host is ok; conflicting is 400; foreign is 403.
        let one = raw(&[(h.clone(), good), (o.clone(), good_o)]);
        assert_eq!(g.check_request(&Uri::from_static("http://chat.allowed.test:8482/"), &one), Ok(()));
        assert_eq!(g.check_request(&Uri::from_static("http://CHAT.allowed.test.:8482/"), &one), Ok(()));
        let abs_ws: Uri = format!("http://chat.allowed.test:8482/ws?window=w&ticket={t}").parse().unwrap();
        assert_eq!(g.check_socket_at(&abs_ws, &one), Ok(()));
        for target in ["http://evil.test:8482/", "http://evil.test:8482/ws?window=w", "http://chat.allowed.test/", "http://chat.allowed.test:8483/ws",
                       "https://chat.allowed.test.attacker.com:8482/ws", "http://127.0.0.1:8482/"] {
            let u: Uri = target.parse().unwrap();
            assert_eq!(g.check_request(&u, &one), Err(StatusCode::BAD_REQUEST), "{target}");
            assert_eq!(g.check_socket_at(&u, &one), Err(StatusCode::BAD_REQUEST), "{target}");
        }
        let foreign = raw(&[(h.clone(), evil), (o.clone(), evil_o)]);
        assert_eq!(g.check_request(&Uri::from_static("http://evil.test:8482/"), &foreign), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_socket_at(&Uri::from_static("http://evil.test:8482/ws"), &foreign), Err(StatusCode::FORBIDDEN));
        let other = raw(&[(h.clone(), good), (o.clone(), "https://127.0.0.1:8482")]);
        assert_eq!(g.check_socket_at(&Uri::from_static("http://chat.allowed.test:8482/ws"), &other), Err(StatusCode::FORBIDDEN));
        let none = raw(&[(o.clone(), good_o)]);
        assert_eq!(g.check_request(&Uri::from_static("http://chat.allowed.test:8482/"), &none), Err(StatusCode::BAD_REQUEST));
        assert_eq!(g.check_request(&root, &none), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn asset_tokens_bind_port_and_bounded_expiry() {
        let a = Guard::new(8700);
        let b = Guard::new(8700);
        let other_port = Guard::with(8702, a.secret.clone(), false, "workbox".into(), &[]);
        assert_eq!(a.secret.len(), 64);
        assert_ne!(a.secret, b.secret);
        let csp = a.files_csp();
        assert_eq!(
            csp,
            "sandbox allow-scripts; default-src http://127.0.0.1:8700 data: blob: 'unsafe-inline'; connect-src http://127.0.0.1:8700; form-action 'none'"
        );
        assert!(csp.starts_with("sandbox") && !csp.contains("allow-same-origin"));
        assert_eq!(ASSET_TOKEN_TTL_SECS, 300);
        assert_eq!(ASSET_TOKEN_MAX_TTL_SECS, 360);
        assert_eq!(STRICT_SANDBOX_CSP, "sandbox");

        let (tok, exp) = a.mint_asset_token();
        assert!(exp >= now_unix_secs());
        assert!(a.verify_asset_token(&tok));
        assert!(!b.verify_asset_token(&tok), "different launch secret must reject");
        assert!(!other_port.verify_asset_token(&tok), "different port must reject even with same secret");

        let expired = a.sign_asset_token_at(now_unix_secs().saturating_sub(1));
        assert!(!a.verify_asset_token(&expired), "expired asset token must be rejected");

        let far_future = a.sign_asset_token_at(now_unix_secs().saturating_add(ASSET_TOKEN_MAX_TTL_SECS + 120));
        assert!(!a.verify_asset_token(&far_future), "far-future asset token must be rejected");

        // Dedicated media_token and asset_token are strictly purpose-separated (never interchangeable).
        let (media_tok, _) = a.mint_media_token();
        assert!(a.verify_media_token(&media_tok));
        assert!(!a.verify_asset_token(&media_tok), "media_token must NEVER pass verify_asset_token");
        assert!(!a.verify_media_token(&tok), "asset_token must NEVER pass verify_media_token");
    }

    #[test]
    fn same_origin_post_and_settings_auth_enforce_exact_origin_and_cli_secret() {
        let g = Guard::with(8700, "settings-sec".into(), false, "workbox".into(), &[]);
        let uri_ticket = Uri::from_static("/auth/ws-ticket");
        let uri_set = Uri::from_static("/settings");

        // POST /auth/* requires exact same-origin (host, port) Origin (never missing, never cross-site).
        assert!(g.check_same_origin_post(&uri_ticket, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)).is_ok());
        assert_eq!(g.check_same_origin_post(&uri_ticket, &headers("127.0.0.1:8700", None, None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_same_origin_post(&uri_ticket, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8702"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_same_origin_post(&uri_ticket, &headers("127.0.0.1:8700", Some("http://localhost:8700"), None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(g.check_same_origin_post(&uri_ticket, &headers("127.0.0.1:8700", Some("https://evil.example"), None)), Err(StatusCode::FORBIDDEN));
        let mut cross = headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None);
        cross.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(g.check_same_origin_post(&uri_ticket, &cross), Err(StatusCode::FORBIDDEN));

        // /settings*: CLI without Origin requires Bearer <settings-key>.
        assert!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", None, Some("Bearer settings-sec"))).is_ok());
        assert_eq!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", None, None)).unwrap_err().0, StatusCode::UNAUTHORIZED);
        assert_eq!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", None, Some("Bearer wrong"))).unwrap_err().0, StatusCode::UNAUTHORIZED);

        // /settings*: browser with exact same-origin Origin succeeds (no device token needed); foreign/mismatched/cross-site refused (403).
        assert!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)).is_ok());
        assert_eq!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", Some("https://evil.example"), None)).unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", Some("http://127.0.0.1:3000"), None)).unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(g.check_settings_auth(&uri_set, &headers("127.0.0.1:8700", Some("null"), None)).unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(g.check_settings_auth(&uri_set, &cross).unwrap_err().0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn any_port_loopback_ssh_forwarding_allows_loopback_ports_and_blocks_rebinding_and_port_mismatch() {
        let g = Guard::with(8700, "settings-sec".into(), false, "workbox".into(), &[]);
        let root = Uri::from_static("/");
        let uri_ticket = Uri::from_static("/auth/ws-ticket");
        let uri_set = Uri::from_static("/settings");

        // Loopback TCP peer: literal loopback Host on any valid port (e.g. ssh -L 8799:127.0.0.1:8700) is accepted.
        for h in ["127.0.0.1:8799", "localhost:8799", "LocalHost:8799", "[::1]:8799"] {
            assert_eq!(g.check_request_for_peer(&root, &headers(h, None, None), true), Ok(()), "{h}");
            let orig = format!("http://{h}");
            let (canon_h, canon_o) = g.check_same_origin_post_for_peer(&uri_ticket, &headers(h, Some(&orig), None), true).unwrap();
            let ticket = g.mint_ws_ticket(&canon_h, &canon_o);
            let ws_uri: Uri = format!("/ws?window=w&ticket={ticket}").parse().unwrap();
            assert_eq!(g.check_socket_at_for_peer(&ws_uri, &headers(h, Some(&orig), None), true), Ok(()), "{h}");
            assert!(g.check_settings_auth_for_peer(&uri_set, &headers(h, Some(&orig), None), true).is_ok(), "{h}");
            // Non-loopback TCP peer must NOT accept arbitrary loopback ports.
            assert_eq!(g.check_request_for_peer(&root, &headers(h, None, None), false), Err(StatusCode::FORBIDDEN), "non-loopback peer {h}");
        }

        // Exact (host, port) Origin binding: another localhost port or mismatched host is 403 even on loopback peer.
        assert_eq!(
            g.check_same_origin_post_for_peer(&uri_ticket, &headers("127.0.0.1:8799", Some("http://127.0.0.1:3000"), None), true),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            g.check_same_origin_post_for_peer(&uri_ticket, &headers("localhost:8799", Some("http://127.0.0.1:8799"), None), true),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            g.check_settings_auth_for_peer(&uri_set, &headers("localhost:8799", Some("http://localhost:3000"), None), true).unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        // DNS rebinding (`evil.com:8799`, `localhost.evil.com:8799`) stays 100% blocked even on loopback peer.
        for bad in ["evil.com:8799", "localhost.evil.com:8799", "127.0.0.1.evil.com:8799", "10.0.0.5:8799", "localhost", "127.0.0.1:0"] {
            assert_eq!(g.check_request_for_peer(&root, &headers(bad, None, None), true), Err(StatusCode::FORBIDDEN), "{bad}");
            assert_eq!(
                g.check_same_origin_post_for_peer(&uri_ticket, &headers(bad, Some(&format!("http://{bad}")), None), true),
                Err(StatusCode::FORBIDDEN),
                "{bad}"
            );
        }

        // files_csp_for_headers binds exact validated forwarded authority (e.g. http://localhost:8799).
        let fwd_csp = g.files_csp_for_headers(&headers("localhost:8799", None, None));
        assert_eq!(
            fwd_csp,
            "sandbox allow-scripts; default-src http://localhost:8799 data: blob: 'unsafe-inline'; connect-src http://localhost:8799; form-action 'none'"
        );
    }

    #[test]
    fn native_ws_token_is_opt_in_non_browser_only_and_distinct_from_settings_secret() {
        let off = Guard::with(8700, "settings-sec".into(), false, "workbox".into(), &[]);
        let on = Guard::with(8700, "settings-sec".into(), false, "workbox".into(), &[]).with_ws_secret(Some("ws-only-sec".into()));
        let with_bearer = |host: &str, origin: Option<&str>, token: Option<&str>| {
            let auth = token.map(|t| format!("Bearer {t}"));
            headers(host, origin, auth.as_deref())
        };
        assert_eq!(off.check_socket(&with_bearer("127.0.0.1:8700", None, Some("ws-only-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(off.check_socket(&with_bearer("127.0.0.1:8700", None, Some("settings-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", None, None)), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", None, Some("wrong"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", None, Some("settings-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", None, Some("ws-only-sec"))), Ok(()));
        assert_eq!(on.check_socket(&with_bearer("localhost:8700", None, Some("ws-only-sec"))), Ok(()));
        assert_eq!(on.check_socket(&with_bearer("evil.example:8700", None, Some("ws-only-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", Some("http://evil.example"), Some("ws-only-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", Some("null"), Some("ws-only-sec"))), Err(StatusCode::FORBIDDEN));
        assert_eq!(on.check_socket(&with_bearer("127.0.0.1:8700", Some("http://127.0.0.1:8700"), Some("ws-only-sec"))), Err(StatusCode::FORBIDDEN));
        let u_ok = ws_uri_with_ticket(&on, "127.0.0.1:8700", "http://127.0.0.1:8700");
        assert_eq!(on.check_socket_at(&u_ok, &headers("127.0.0.1:8700", Some("http://127.0.0.1:8700"), None)), Ok(()));
        assert!(!on.check_secret(&with_bearer("127.0.0.1:8700", None, Some("ws-only-sec"))));
        assert!(on.check_secret(&with_bearer("127.0.0.1:8700", None, Some("settings-sec"))));
        let fresh = Guard::new(8700).with_native_ws_token(true);
        let ws = fresh.ws_secret.as_deref().unwrap();
        assert_eq!(ws.len(), 64);
        assert_ne!(ws, fresh.secret);
        let dir = std::env::temp_dir().join(format!("pioneer-ws-key-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        fresh.write_ws_key(&dir);
        let key_file = dir.join("ws-key");
        assert_eq!(std::fs::read_to_string(&key_file).unwrap().trim(), ws);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
        let disabled = Guard::new(8700).with_native_ws_token(false);
        disabled.write_ws_key(&dir);
        assert!(!key_file.exists(), "stale ws-key must be removed when disabled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_case_2() {
        let got = encode_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?"));
        assert_eq!(got, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }
}
