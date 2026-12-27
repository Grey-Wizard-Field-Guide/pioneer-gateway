//! May a web address be shown inside another page? Before the Browser pane shows an address whose
//! domain is not on Settings' "Open in their own tab" list, the page asks the host, once per address: the
//! host fetches it, without the person's sign-in, following redirects to where it ends, and reads
//! that last answer's `X-Frame-Options` and its Content-Security-Policy's `frame-ancestors`. One that
//! refuses opens in its own browser tab instead, silently. Kept per address, not per site: one page of a
//! site may redirect to a page that refuses while the rest may be shown. The answer also says whether the
//! address is a PDF (the pane shows a PDF without the iframe's sandbox attribute, which would block
//! Chromium's viewer).
//!
//! The fetch is `curl`'s (the machine's own client; the host has no HTTP client of its own): http and
//! https only, redirects followed, five seconds at most. An address that can't be fetched is shown in
//! the pane, where the browser says what it finds.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use wire::FrameAnswer;

/// What the host has learnt of each address, for as long as it runs.
#[derive(Default)]
pub struct FrameChecks {
    known: Mutex<HashMap<String, FrameAnswer>>,
}

/// What an answer is kept under: the address without its fragment (where it redirects to, whether it
/// refuses and whether it is a PDF are the address's, not its site's); `None` if it is not http(s).
pub fn key(url: &str) -> Option<String> {
    origin(url)?;
    Some(url.split('#').next().unwrap_or(url).to_owned())
}

/// An address's origin, lower case (`http://127.0.0.1:8399`); `None` if it is not http(s).
pub fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("").to_ascii_lowercase();
    (!host.is_empty()).then(|| format!("{scheme}://{host}"))
}

/// The decision from an answer's headers (names lower case). `frame-ancestors` wins over
/// `X-Frame-Options`, as in browsers; it allows this app only with `*` or a source naming this machine.
pub fn decide(headers: &[(String, String)]) -> FrameAnswer {
    let pdf = headers.iter().any(|(k, v)| k == "content-type" && v.trim().to_ascii_lowercase().starts_with("application/pdf"));
    let ancestors: Option<Vec<String>> = headers
        .iter()
        .filter(|(k, _)| k == "content-security-policy")
        .flat_map(|(_, v)| v.split(';'))
        .map(str::trim)
        .find_map(|d| {
            let mut w = d.split_whitespace();
            (w.next()?.eq_ignore_ascii_case("frame-ancestors")).then(|| w.map(|s| s.to_ascii_lowercase()).collect())
        });
    if let Some(src) = ancestors {
        let ok = src.iter().any(|s| s == "*" || s.contains("127.0.0.1") || s.contains("localhost"));
        let why = if ok { "its frame-ancestors allow this app".to_owned() } else { format!("frame-ancestors {}", src.join(" ")) };
        return FrameAnswer { allows: ok, pdf, why };
    }
    if let Some((_, v)) = headers.iter().find(|(k, _)| k == "x-frame-options") {
        return FrameAnswer { allows: false, pdf, why: format!("X-Frame-Options {}", v.trim()) };
    }
    FrameAnswer { allows: true, pdf, why: "it sends neither X-Frame-Options nor frame-ancestors".into() }
}

/// The last response's headers in `curl -D -`'s output (one block per redirect).
pub fn last_headers(raw: &str) -> Vec<(String, String)> {
    let blocks: Vec<&str> = raw.split("\r\n\r\n").map(str::trim).filter(|b| b.starts_with("HTTP/")).collect();
    let Some(last) = blocks.last() else { return vec![] };
    last.lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect()
}

impl FrameChecks {
    /// The answer for an address: the one learnt for it, else asked now.
    pub async fn check(&self, url: &str) -> Result<FrameAnswer, String> {
        self.check_with_ports(url, Vec::new()).await
    }

    /// Check whether `url` may be framed, allowing explicitly registered active project service
    /// ports on loopback while blocking private/internal/metadata IPs via [`crate::net_guard`].
    pub async fn check_with_ports(&self, url: &str, allowed_local_ports: Vec<u16>) -> Result<FrameAnswer, String> {
        let Some(addr) = key(url) else { return Err("only http and https addresses are checked".into()) };
        if let Some(a) = self.known.lock().unwrap().get(&addr) {
            return Ok(a.clone());
        }
        let a = fetch(url, allowed_local_ports).await;
        eprintln!("browser: {addr} {} ({})", if a.allows { "may be shown in the pane" } else { "refuses the pane" }, a.why);
        self.known.lock().unwrap().insert(addr, a.clone());
        Ok(a)
    }
}

async fn fetch(url: &str, allowed_local_ports: Vec<u16>) -> FrameAnswer {
    let policy = crate::net_guard::NetPolicy {
        allow_loopback_ports: allowed_local_ports,
        allow_any_user_loopback: false,
        allow_private_network: false,
        blocked_loopback_ports: Vec::new(),
        max_redirects: 3,
    };
    let resp = match crate::net_guard::get_following_redirects(
        url,
        &policy,
        &[("accept", "text/html,application/xhtml+xml,application/pdf,*/*")],
        Duration::from_secs(5),
        Duration::from_secs(3),
        Some("Mozilla/5.0 (X11; Linux x86_64)"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return FrameAnswer {
                allows: true,
                pdf: false,
                why: format!("could not be checked ({e}); shown in the pane"),
            };
        }
    };
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_ascii_lowercase(), s.to_owned())))
        .collect();
    if headers.is_empty() {
        return FrameAnswer {
            allows: true,
            pdf: false,
            why: "could not be checked (no response headers); shown in the pane".into(),
        };
    }
    decide(&headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// As the sites answered (`curl -sL -D-`).
    #[test]
    fn a_site_refuses_by_either_header_and_frame_ancestors_wins() {
        assert!(!decide(&h(&[("x-frame-options", "deny"), ("content-security-policy", "default-src 'none'; frame-ancestors 'none'")])).allows);
        assert!(!decide(&h(&[("x-frame-options", "SAMEORIGIN")])).allows);
        assert!(!decide(&h(&[("content-security-policy", "frame-ancestors 'self' https://*.x.com")])).allows);
        assert!(decide(&h(&[("content-type", "text/html")])).allows);
        assert!(decide(&h(&[("content-security-policy", "frame-ancestors *"), ("x-frame-options", "DENY")])).allows);
        assert!(decide(&h(&[("content-security-policy", "frame-ancestors http://127.0.0.1:*")])).allows);
        let pdf = decide(&h(&[("content-type", "application/pdf")]));
        assert!(pdf.allows && pdf.pdf);
    }

    #[test]
    fn the_last_answer_after_redirects_is_read() {
        let raw = "HTTP/1.1 301 Moved\r\nLocation: /b\r\nX-Frame-Options: DENY\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n";
        assert_eq!(last_headers(raw), h(&[("content-type", "text/html")]));
        assert_eq!(origin("HTTPS://Docs.rs/dioxus/latest/"), Some("https://docs.rs".into()));
        assert_eq!(origin("http://127.0.0.1:8399/allow/one"), Some("http://127.0.0.1:8399".into()));
        assert_eq!(origin("file:///etc/passwd"), None);
        assert_eq!(origin("javascript:alert(1)"), None);
        assert_eq!(key("https://arxiv.org/pdf/1.pdf"), Some("https://arxiv.org/pdf/1.pdf".into()));
        assert_eq!(key("https://arxiv.org/abs/1#s2"), Some("https://arxiv.org/abs/1".into()));
        assert_eq!(key("file:///etc/passwd"), None);
    }
}
