//! Outbound HTTP SSRF protection shared by `/web-media`, `speech.rs`, and `frame.rs`.
//!
//! Defends against SSRF, DNS rebinding, IPv4-mapped IPv6 bypasses, internal single-label hostnames,
//! cloud metadata endpoints (`169.254.169.254`, `fe80::/10`), RFC1918/CGNAT-Tailscale/ULA ranges,
//! and unchecked HTTP redirects by resolving DNS before connecting, validating every resolved IP
//! against an explicit [`NetPolicy`], pinning the validated socket addresses via
//! `reqwest::ClientBuilder::resolve_to_addrs`, and re-validating every redirect hop manually.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// Outbound connection policy for [`resolve_and_validate`] and [`get_following_redirects`].
#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    /// Loopback ports explicitly allowed (for example, active registered project services).
    pub allow_loopback_ports: Vec<u16>,
    /// Allow loopback on non-protected user ports (e.g. a local self-hosted speech server).
    pub allow_any_user_loopback: bool,
    /// Allow non-metadata private network ranges (RFC1918, non-metadata CGNAT `100.64.0.0/10`,
    /// non-metadata ULA `fc00::/7`) for LAN/Tailscale model endpoints. Link-local, metadata
    /// (`169.254.0.0/16`, `100.100.100.200`, `fe80::/10`, `fd00:ec2::254`), NAT64, unspecified,
    /// multicast, and broadcast remain strictly blocked.
    pub allow_private_network: bool,
    /// Loopback ports always blocked even when `allow_any_user_loopback` is true (Pioneer infra ports).
    pub blocked_loopback_ports: Vec<u16>,
    /// Maximum number of HTTP redirects to follow (`0` disables redirects).
    pub max_redirects: usize,
}

/// Parsed HTTP(S) URL components (strictly `http` or `https`, no backslashes or embedded userinfo).
/// `url` has its host normalized (trailing dots removed) so the DNS pin key `host` and the
/// `reqwest::Url` passed to `client.get`/`client.post` are guaranteed identical by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub url: reqwest::Url,
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

/// Parse an `http://` or `https://` URL using `reqwest::Url::parse`, rejecting backslashes,
/// control characters, non-HTTP(S) schemes, embedded credentials (`user:pass@host`), and invalid
/// hosts/ports, and normalizing trailing dots directly onto the stored `reqwest::Url`.
pub fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, String> {
    let trimmed = url.trim();
    if trimmed.contains('\\') || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid URL: backslash or control character not allowed".to_owned());
    }
    let mut parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid URL: {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("unsupported URL scheme: {scheme}"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("invalid URL: embedded credentials not allowed".to_owned());
    }
    let port = parsed
        .port_or_known_default()
        .filter(|n| *n > 0)
        .ok_or_else(|| "invalid URL port".to_owned())?;
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| "invalid URL host".to_owned())?
        .to_owned();
    let host = if let Some(inner) = raw_host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        inner.to_ascii_lowercase()
    } else {
        let norm = raw_host.trim_end_matches('.').to_ascii_lowercase();
        if norm.is_empty() {
            return Err("invalid URL host".to_owned());
        }
        if norm != raw_host {
            parsed
                .set_host(Some(&norm))
                .map_err(|e| format!("invalid URL host: {e}"))?;
        }
        norm
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid URL host".to_owned());
    }
    parsed.set_fragment(None);
    Ok(ParsedHttpUrl { url: parsed, scheme, host, port })
}

/// Resolve a `Location` header relative to `base` (`http://` or `https://`), rejecting backslashes
/// and re-validating through [`parse_http_url`].
pub fn resolve_redirect_url(base: &ParsedHttpUrl, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err("empty redirect location".into());
    }
    if loc.contains('\\') || loc.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid redirect location: backslash or control character not allowed".into());
    }
    let joined = base
        .url
        .join(loc)
        .map_err(|e| format!("invalid redirect location: {e}"))?;
    let validated = parse_http_url(joined.as_str())?;
    Ok(validated.url.into())
}

fn is_loopback_allowed(port: u16, policy: &NetPolicy) -> bool {
    if policy.blocked_loopback_ports.contains(&port) {
        return false;
    }
    policy.allow_loopback_ports.contains(&port) || policy.allow_any_user_loopback
}

/// Check whether `host` (already normalized lowercase without trailing dot) is a single-label
/// internal hostname or `.local` / `.internal` host that should not be contacted directly.
pub fn is_blocked_hostname(host: &str, port: u16, policy: &NetPolicy) -> Option<&'static str> {
    if host.parse::<IpAddr>().is_ok() {
        return None;
    }
    if host == "metadata"
        || host == "metadata.google.internal"
        || host.ends_with(".metadata.google.internal")
    {
        return Some("cloud metadata hostname");
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return (!is_loopback_allowed(port, policy)).then_some("loopback hostname");
    }
    if !host.contains('.') {
        return Some("single-label internal hostname");
    }
    if host.ends_with(".local") || host.ends_with(".internal") {
        return Some("internal hostname");
    }
    None
}

fn check_ipv4(ip: Ipv4Addr, port: u16, policy: &NetPolicy) -> Option<&'static str> {
    let o = ip.octets();
    if ip.is_loopback() {
        return if policy.blocked_loopback_ports.contains(&port) {
            Some("protected local service port")
        } else if is_loopback_allowed(port, policy) {
            None
        } else {
            Some("loopback address")
        };
    }
    if ip.is_unspecified() || o[0] == 0 {
        return Some("unspecified address");
    }
    if ip.is_link_local() {
        return Some("link-local/metadata address");
    }
    // Alibaba Cloud metadata endpoint inside 100.64.0.0/10 — always blocked.
    if o == [100, 100, 100, 200] {
        return Some("cloud metadata address");
    }
    if ip.is_private() {
        return (!policy.allow_private_network).then_some("private network address");
    }
    // RFC 6598 CGNAT / Tailscale (100.64.0.0/10)
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return (!policy.allow_private_network).then_some("CGNAT/private mesh address");
    }
    if ip.is_multicast() || ip.is_broadcast() {
        return Some("multicast/broadcast address");
    }
    // Reserved / benchmarking / documentation ranges
    if (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 240
    {
        return Some("reserved address");
    }
    None
}

fn check_ipv6(ip: Ipv6Addr, port: u16, policy: &NetPolicy) -> Option<&'static str> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return check_ipv4(v4, port, policy);
    }
    if ip.is_loopback() {
        return if policy.blocked_loopback_ports.contains(&port) {
            Some("protected local service port")
        } else if is_loopback_allowed(port, policy) {
            None
        } else {
            Some("loopback address")
        };
    }
    if ip.is_unspecified() {
        return Some("unspecified address");
    }
    let segs = ip.segments();
    // Link-local fe80::/10
    if (segs[0] & 0xffc0) == 0xfe80 {
        return Some("link-local/metadata address");
    }
    // AWS IPv6 IMDS (`fd00:ec2::254`) inside fc00::/7 — always blocked.
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return Some("cloud metadata address");
    }
    // NAT64 well-known (64:ff9b::/96) & local-use (64:ff9b:1::/48) — always blocked.
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && ((segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0) || segs[2] == 0x0001)
    {
        return Some("NAT64 address");
    }
    // Unique Local Address fc00::/7
    if (segs[0] & 0xfe00) == 0xfc00 {
        return (!policy.allow_private_network).then_some("ULA private address");
    }
    if ip.is_multicast() {
        return Some("multicast address");
    }
    None
}

/// Validate a resolved IP address and port against `policy`. Returns `Some(reason)` if blocked.
pub fn is_blocked_ip(ip: IpAddr, port: u16, policy: &NetPolicy) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => check_ipv4(v4, port, policy),
        IpAddr::V6(v6) => check_ipv6(v6, port, policy),
    }
}

/// Resolve `url`'s DNS before connecting and verify every resolved IP address against `policy`.
/// Returns the parsed URL and validated [`SocketAddr`] list ready to pin into `reqwest`.
pub async fn resolve_and_validate(
    url: &str,
    policy: &NetPolicy,
) -> Result<(ParsedHttpUrl, Vec<SocketAddr>), String> {
    let parsed = parse_http_url(url)?;
    if let Some(why) = is_blocked_hostname(&parsed.host, parsed.port, policy) {
        return Err(format!("blocked host ({why})"));
    }
    let addrs: Vec<SocketAddr> = if let Ok(ip) = parsed.host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, parsed.port)]
    } else {
        tokio::net::lookup_host((parsed.host.as_str(), parsed.port))
            .await
            .map_err(|e| format!("DNS resolution failed: {e}"))?
            .collect()
    };
    if addrs.is_empty() {
        return Err("host resolved to no addresses".into());
    }
    for addr in &addrs {
        if let Some(why) = is_blocked_ip(addr.ip(), parsed.port, policy) {
            return Err(format!("blocked address ({why})"));
        }
    }
    Ok((parsed, addrs))
}

/// Build a `reqwest::Client` pinned to `addrs` (eliminating DNS rebinding) with redirects
/// and environment proxies disabled (`.no_proxy()`).
pub fn build_pinned_client(
    host: &str,
    addrs: &[SocketAddr],
    timeout: Duration,
    connect_timeout: Duration,
    user_agent: Option<&str>,
) -> Result<reqwest::Client, String> {
    let mut cli = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .resolve_to_addrs(host, addrs);
    if let Some(ua) = user_agent {
        cli = cli.user_agent(ua);
    }
    cli.build().map_err(|e| format!("HTTP client error: {e}"))
}

/// Perform an outbound `GET` validating DNS/IPs and following up to `policy.max_redirects`
/// redirects, re-validating and re-pinning every hop before connecting.
pub async fn get_following_redirects(
    url: &str,
    policy: &NetPolicy,
    extra_headers: &[(&str, &str)],
    timeout: Duration,
    connect_timeout: Duration,
    user_agent: Option<&str>,
) -> Result<reqwest::Response, String> {
    let mut current = url.to_owned();
    for hop in 0..=policy.max_redirects {
        let (parsed, addrs) = resolve_and_validate(&current, policy).await?;
        let client = build_pinned_client(&parsed.host, &addrs, timeout, connect_timeout, user_agent)?;
        let mut req = client.get(parsed.url.clone());
        for (k, v) in extra_headers {
            req = req.header(*k, *v);
        }
        let resp = req.send().await.map_err(|e| format!("request failed: {e}"))?;
        let code = resp.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            if hop >= policy.max_redirects {
                return Err(format!("too many redirects (limit {})", policy.max_redirects));
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect missing Location header".to_owned())?;
            current = resolve_redirect_url(&parsed, loc)?;
            continue;
        }
        return Ok(resp);
    }
    Err(format!("too many redirects (limit {})", policy.max_redirects))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn blocks_private_metadata_loopback_cgnat_ula_and_internal_hosts() {
        let strict = NetPolicy::default();
        for bad in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.10",
            "100.64.0.1",
            "100.100.100.100",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "0.0.0.0",
            "::",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(is_blocked_ip(ip, 80, &strict).is_some(), "expected {bad} to be blocked");
        }
        // Public IPv4/IPv6 allowed.
        assert!(is_blocked_ip("93.184.216.34".parse().unwrap(), 443, &strict).is_none());
        assert!(is_blocked_ip("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap(), 443, &strict).is_none());

        // Single-label internal & .local / .internal blocked.
        assert!(is_blocked_hostname("metadata", 80, &strict).is_some());
        assert!(is_blocked_hostname("intranet", 80, &strict).is_some());
        assert!(is_blocked_hostname("localhost", 8080, &strict).is_some());
        assert!(is_blocked_hostname("printer.local", 80, &strict).is_some());
        assert!(is_blocked_hostname("service.internal", 80, &strict).is_some());
        assert!(is_blocked_hostname("example.com", 443, &strict).is_none());

        // Registered active project service port on loopback is allowed.
        let with_svc = NetPolicy {
            allow_loopback_ports: vec![8742],
            ..Default::default()
        };
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap(), 8742, &with_svc).is_none());
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap(), 8700, &with_svc).is_some());
        assert!(is_blocked_hostname("localhost", 8742, &with_svc).is_none());

        // Speech policy allows user loopback ports while blocking protected Pioneer infra ports and metadata.
        let speech_pol = NetPolicy {
            allow_any_user_loopback: true,
            blocked_loopback_ports: vec![8700, 8701],
            max_redirects: 0,
            ..Default::default()
        };
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap(), 9090, &speech_pol).is_none());
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap(), 8700, &speech_pol).is_some());
        assert!(is_blocked_ip("169.254.169.254".parse().unwrap(), 80, &speech_pol).is_some());

        // Summarizer policy allows RFC1918 / non-metadata CGNAT / non-metadata ULA while STILL
        // refusing cloud metadata (`100.100.100.200`, `fd00:ec2::254`, `169.254.169.254`),
        // NAT64 (`64:ff9b::/96`), IPv4-mapped metadata/unspecified, and protected loopback ports.
        let summ_pol = NetPolicy {
            allow_any_user_loopback: true,
            allow_private_network: true,
            blocked_loopback_ports: vec![8318, 8111],
            max_redirects: 0,
            ..Default::default()
        };
        for ok_ip in ["127.0.0.1", "::1", "10.0.0.5", "172.16.1.2", "192.168.1.20", "100.64.5.6", "fd12::42"] {
            assert!(
                is_blocked_ip(ok_ip.parse().unwrap(), 11434, &summ_pol).is_none(),
                "expected {ok_ip} allowed under summarizer policy"
            );
        }
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap(), 8318, &summ_pol).is_some());
        assert!(is_blocked_ip("::1".parse().unwrap(), 8111, &summ_pol).is_some());
        for always_bad in [
            "100.100.100.200",
            "::ffff:100.100.100.200",
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "0.0.0.0",
            "::ffff:0.0.0.0",
            "::",
            "fe80::1",
            "fd00:ec2::254",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
        ] {
            assert!(
                is_blocked_ip(always_bad.parse().unwrap(), 11434, &summ_pol).is_some(),
                "expected {always_bad} blocked even with allow_private_network=true"
            );
        }
        assert!(is_blocked_hostname("metadata.google.internal", 80, &summ_pol).is_some());
        assert!(is_blocked_hostname("sub.metadata.google.internal", 80, &summ_pol).is_some());
    }

    #[tokio::test]
    async fn redirect_hop_to_disallowed_loopback_port_is_blocked() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        let redir = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_port = redir.local_addr().unwrap().port();

        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = redir.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/secret.mp3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        // Allow only `redir_port`, NOT `target_port`: hop 1 succeeds, hop 2 must be rejected before connecting!
        let pol = NetPolicy {
            allow_loopback_ports: vec![redir_port],
            max_redirects: 3,
            ..Default::default()
        };
        let err = get_following_redirects(
            &format!("http://127.0.0.1:{redir_port}/a.mp3"),
            &pol,
            &[],
            Duration::from_secs(5),
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap_err();
        assert!(err.contains("blocked address"), "expected blocked redirect hop, got: {err}");
        let _ = srv.await;
    }

    #[test]
    fn rejects_backslash_authority_bypass_and_normalizes_trailing_dots_onto_url() {
        for bad in [
            "http://example.com\\@127.0.0.1/",
            "http://127.0.0.1\\@example.com/",
            "http://example.com\\anything",
            "https://example.com/path\\back",
            "http://user:pass@example.com/",
            "file:///etc/passwd",
            "ftp://example.com/a",
        ] {
            assert!(parse_http_url(bad).is_err(), "expected rejection for {bad}");
        }

        let norm = parse_http_url("http://Example.COM./a?x=1#frag").expect("trailing-dot URL must parse");
        assert_eq!(norm.host, "example.com");
        assert_eq!(norm.port, 80);
        assert_eq!(norm.url.host_str(), Some("example.com"));
        assert_eq!(norm.url.as_str(), "http://example.com/a?x=1");

        let multi = parse_http_url("https://example.com...:8443/b").expect("multi trailing dot must normalize");
        assert_eq!(multi.host, "example.com");
        assert_eq!(multi.port, 8443);
        assert_eq!(multi.url.as_str(), "https://example.com:8443/b");

        assert!(resolve_redirect_url(&norm, "http://example.com\\@127.0.0.1/").is_err());
        let rel = resolve_redirect_url(&norm, "/next").expect("relative redirect must resolve");
        assert_eq!(rel, "http://example.com/next");
    }
}
