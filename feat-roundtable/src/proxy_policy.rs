//! Strict fail-closed proxy allowlist, decode-once path/query sanitizer, port guard, and
//! schema-validated write payloads for the `round-table-2d` Gateway proxy.

use serde::{Deserialize, Serialize};

/// Known local Pioneer infrastructure ports refused as upstream `service_port` targets in
/// addition to the Gateway's own listen port and any dynamically configured local ports.
pub const RESERVED_PIONEER_PORTS: &[u16] = &[
    8701,
    8711,
    8110,
    8111,
    8491,
    8317,
    8318,
];

/// Maximum length of a desk piece identifier accepted in placement/release payloads.
pub const MAX_PIECE_LEN: usize = 128;
/// Maximum length of a semantic search query `q` (in Unicode scalar values).
pub const MAX_SEARCH_QUERY_CHARS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMethod {
    Read,
    WritePost,
    WriteDelete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedUpstream {
    /// Clean canonical upstream path (starting with `/`) and optional percent-encoded query.
    pub path_and_query: String,
    /// True when the operation requires `allow_writes == true` in feature settings.
    pub requires_allow_writes: bool,
    /// Freshly serialized JSON body for write calls (`None` for reads).
    pub outbound_body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyPolicyError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl ProxyPolicyError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DeskPlacePayload {
    piece: String,
    x: f64,
    z: f64,
    #[serde(default)]
    yaw: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DeskDeletePayload {
    piece: String,
}

/// Verify that `port` is a valid non-privileged port (`1024..=65535`) and is neither a reserved
/// Pioneer infrastructure port nor in `extra_forbidden_ports`.
pub fn validate_service_port(
    port: u16,
    extra_forbidden_ports: &[u16],
) -> Result<u16, ProxyPolicyError> {
    if port < 1024
        || RESERVED_PIONEER_PORTS.contains(&port)
        || extra_forbidden_ports.contains(&port)
    {
        return Err(ProxyPolicyError::new(
            400,
            "INVALID_SERVICE_PORT",
            format!("service port {port} is not permitted for the map service"),
        ));
    }
    Ok(port)
}

/// Verify the upstream `Server` response header belongs to `spike-service`.
pub fn is_recognised_server_header(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| v.starts_with("spike-service"))
}

/// Percent-decode `raw` strictly once. Rejects malformed `%` escapes, remaining `%` characters
/// (double-encoding), NUL bytes, control characters, and non-UTF-8 byte sequences.
pub fn decode_once_strict(raw: &str) -> Result<String, ProxyPolicyError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return Err(ProxyPolicyError::new(
                    400,
                    "INVALID_ENCODING",
                    "incomplete percent-encoding in request",
                ));
            }
            let hi = from_hex(bytes[i + 1]).ok_or_else(|| {
                ProxyPolicyError::new(400, "INVALID_ENCODING", "invalid percent-encoding hex")
            })?;
            let lo = from_hex(bytes[i + 2]).ok_or_else(|| {
                ProxyPolicyError::new(400, "INVALID_ENCODING", "invalid percent-encoding hex")
            })?;
            let decoded = (hi << 4) | lo;
            out.push(decoded);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    let s = String::from_utf8(out).map_err(|_| {
        ProxyPolicyError::new(400, "INVALID_ENCODING", "non-UTF-8 sequence in request")
    })?;
    if s.contains('%') {
        return Err(ProxyPolicyError::new(
            400,
            "INVALID_ENCODING",
            "double-encoded percent sequence is not allowed",
        ));
    }
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ProxyPolicyError::new(
            400,
            "INVALID_ENCODING",
            "control characters are not allowed",
        ));
    }
    Ok(s)
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-encode an outbound query parameter value (RFC 3986 unreserved characters only).
pub fn percent_encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_sha40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn valid_view_stem(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn valid_piece_id(s: &str) -> bool {
    let len = s.chars().count();
    len >= 1
        && len <= MAX_PIECE_LEN
        && s.chars().all(|c| !c.is_control() && c != '\0')
}

fn split_clean_segments(raw_subpath: &str) -> Result<Vec<String>, ProxyPolicyError> {
    let trimmed = raw_subpath.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(ProxyPolicyError::new(
            404,
            "ROUTE_NOT_ALLOWED",
            "empty subpath is not allowed",
        ));
    }
    if trimmed.contains('\\') {
        return Err(ProxyPolicyError::new(
            400,
            "INVALID_PATH",
            "backslash in path is not allowed",
        ));
    }
    let mut segs = Vec::new();
    for raw_seg in trimmed.split('/') {
        if raw_seg.is_empty() {
            return Err(ProxyPolicyError::new(
                400,
                "INVALID_PATH",
                "empty path segment is not allowed",
            ));
        }
        let decoded = decode_once_strict(raw_seg)?;
        if decoded.contains('/')
            || decoded.contains('\\')
            || decoded.starts_with('.')
            || decoded.is_empty()
        {
            return Err(ProxyPolicyError::new(
                400,
                "INVALID_PATH",
                "invalid path segment",
            ));
        }
        segs.push(decoded);
    }
    Ok(segs)
}

fn parse_query_pairs(raw_query: Option<&str>) -> Result<Vec<(String, String)>, ProxyPolicyError> {
    let Some(q) = raw_query.filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for part in q.split('&') {
        if part.is_empty() {
            return Err(ProxyPolicyError::new(
                400,
                "INVALID_QUERY",
                "empty query parameter is not allowed",
            ));
        }
        let (rk, rv) = part.split_once('=').ok_or_else(|| {
            ProxyPolicyError::new(400, "INVALID_QUERY", "query parameter missing '='")
        })?;
        let k = decode_once_strict(rk)?;
        let v = decode_once_strict(rv)?;
        pairs.push((k, v));
    }
    Ok(pairs)
}

/// Validate an incoming proxy call (method, raw subpath, raw query string, and raw body bytes)
/// against the exact allowlist, rebuilding the outbound path, query, and JSON body strictly from
/// validated tokens.
pub fn validate_proxy_request(
    method: ProxyMethod,
    raw_subpath: &str,
    raw_query: Option<&str>,
    raw_body: &[u8],
) -> Result<ValidatedUpstream, ProxyPolicyError> {
    let segs = split_clean_segments(raw_subpath)?;
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let query = parse_query_pairs(raw_query)?;

    match method {
        ProxyMethod::Read => validate_read(&refs, &query),
        ProxyMethod::WritePost => {
            if !query.is_empty() {
                return Err(ProxyPolicyError::new(
                    400,
                    "INVALID_QUERY",
                    "write endpoints do not accept query parameters",
                ));
            }
            validate_write_post(&refs, raw_body)
        }
        ProxyMethod::WriteDelete => {
            if !query.is_empty() {
                return Err(ProxyPolicyError::new(
                    400,
                    "INVALID_QUERY",
                    "write endpoints do not accept query parameters",
                ));
            }
            validate_write_delete(&refs, raw_body)
        }
    }
}

fn ensure_no_query(query: &[(String, String)]) -> Result<(), ProxyPolicyError> {
    if query.is_empty() {
        Ok(())
    } else {
        Err(ProxyPolicyError::new(
            400,
            "INVALID_QUERY",
            "unexpected query parameters for this route",
        ))
    }
}

fn validate_read(
    segs: &[&str],
    query: &[(String, String)],
) -> Result<ValidatedUpstream, ProxyPolicyError> {
    let path_and_query = match segs {
        ["api", "projects"] => {
            ensure_no_query(query)?;
            "/api/projects".to_owned()
        }
        ["api", "projects", slug] if valid_slug(slug) => {
            ensure_no_query(query)?;
            format!("/api/projects/{slug}")
        }
        ["api", "projects", slug, "repos", repo, "room"]
            if valid_slug(slug) && valid_slug(repo) =>
        {
            let mut at_val: Option<&str> = None;
            for (k, v) in query {
                if k != "at" || at_val.is_some() || !valid_sha40(v) {
                    return Err(ProxyPolicyError::new(
                        400,
                        "INVALID_QUERY",
                        "room route accepts only optional 'at' with a 40-character lowercase hex commit SHA",
                    ));
                }
                at_val = Some(v.as_str());
            }
            match at_val {
                Some(sha) => format!("/api/projects/{slug}/repos/{repo}/room?at={sha}"),
                None => format!("/api/projects/{slug}/repos/{repo}/room"),
            }
        }
        ["api", "projects", slug, "repos", repo, "commits"]
            if valid_slug(slug) && valid_slug(repo) =>
        {
            ensure_no_query(query)?;
            format!("/api/projects/{slug}/repos/{repo}/commits")
        }
        ["api", "projects", slug, "search"] if valid_slug(slug) => {
            let mut q_val: Option<&str> = None;
            for (k, v) in query {
                if k != "q" || q_val.is_some() {
                    return Err(ProxyPolicyError::new(
                        400,
                        "INVALID_QUERY",
                        "search route accepts only a single 'q' parameter",
                    ));
                }
                let chars = v.chars().count();
                if chars == 0
                    || chars > MAX_SEARCH_QUERY_CHARS
                    || v.chars().any(|c| c.is_control() || c == '\0')
                {
                    return Err(ProxyPolicyError::new(
                        400,
                        "INVALID_QUERY",
                        "search query must be 1..=256 printable characters",
                    ));
                }
                q_val = Some(v.as_str());
            }
            let q = q_val.ok_or_else(|| {
                ProxyPolicyError::new(400, "INVALID_QUERY", "search route requires 'q'")
            })?;
            format!(
                "/api/projects/{slug}/search?q={}",
                percent_encode_query_value(q)
            )
        }
        ["maps", "index.json"] => {
            ensure_no_query(query)?;
            "/maps/index.json".to_owned()
        }
        ["maps", "projects", slug, repo, file] if valid_slug(slug) && valid_slug(repo) => {
            ensure_no_query(query)?;
            let stem = file.strip_suffix(".json").filter(|s| valid_view_stem(s)).ok_or_else(|| {
                ProxyPolicyError::new(404, "ROUTE_NOT_ALLOWED", "map file name is not allowed")
            })?;
            format!("/maps/projects/{slug}/{repo}/{stem}.json")
        }
        ["maps", "projects", slug, repo, "at", sha, file]
            if valid_slug(slug) && valid_slug(repo) && valid_sha40(sha) =>
        {
            ensure_no_query(query)?;
            let stem = file.strip_suffix(".json").filter(|s| valid_view_stem(s)).ok_or_else(|| {
                ProxyPolicyError::new(404, "ROUTE_NOT_ALLOWED", "map file name is not allowed")
            })?;
            format!("/maps/projects/{slug}/{repo}/at/{sha}/{stem}.json")
        }
        _ => {
            return Err(ProxyPolicyError::new(
                404,
                "ROUTE_NOT_ALLOWED",
                "read route is not on the map service allowlist",
            ));
        }
    };

    Ok(ValidatedUpstream {
        path_and_query,
        requires_allow_writes: false,
        outbound_body: None,
    })
}

fn validate_write_post(segs: &[&str], raw_body: &[u8]) -> Result<ValidatedUpstream, ProxyPolicyError> {
    if segs.last() == Some(&"run") {
        return Err(ProxyPolicyError::new(
            404,
            "ROUTE_NOT_ALLOWED",
            "run endpoint is explicitly disabled",
        ));
    }
    match segs {
        ["api", "projects", slug, "repos", repo, "room", "desks"]
            if valid_slug(slug) && valid_slug(repo) =>
        {
            let payload: DeskPlacePayload = serde_json::from_slice(raw_body).map_err(|_| {
                ProxyPolicyError::new(
                    400,
                    "INVALID_PAYLOAD",
                    "desk placement body must be a JSON object with piece, x, z, and optional yaw",
                )
            })?;
            if !valid_piece_id(&payload.piece)
                || !payload.x.is_finite()
                || !payload.z.is_finite()
                || !payload.yaw.is_finite()
            {
                return Err(ProxyPolicyError::new(
                    400,
                    "INVALID_PAYLOAD",
                    "desk placement requires a valid piece id and finite coordinates",
                ));
            }
            let clean = serde_json::to_string(&payload).map_err(|_| {
                ProxyPolicyError::new(400, "INVALID_PAYLOAD", "cannot serialize desk placement")
            })?;
            Ok(ValidatedUpstream {
                path_and_query: format!("/api/projects/{slug}/repos/{repo}/room/desks"),
                requires_allow_writes: false,
                outbound_body: Some(clean),
            })
        }
        ["api", "projects", slug, "repos", repo, "generate"]
            if valid_slug(slug) && valid_slug(repo) =>
        {
            Ok(ValidatedUpstream {
                path_and_query: format!("/api/projects/{slug}/repos/{repo}/generate"),
                requires_allow_writes: true,
                outbound_body: Some("{}".to_owned()),
            })
        }
        ["api", "projects", slug, "repos", repo, "commits", sha, "maps"]
            if valid_slug(slug) && valid_slug(repo) && valid_sha40(sha) =>
        {
            Ok(ValidatedUpstream {
                path_and_query: format!("/api/projects/{slug}/repos/{repo}/commits/{sha}/maps"),
                requires_allow_writes: true,
                outbound_body: Some("{}".to_owned()),
            })
        }
        ["api", "projects", slug, "flush"] if valid_slug(slug) => Ok(ValidatedUpstream {
            path_and_query: format!("/api/projects/{slug}/flush"),
            requires_allow_writes: true,
            outbound_body: Some("{}".to_owned()),
        }),
        _ => Err(ProxyPolicyError::new(
            404,
            "ROUTE_NOT_ALLOWED",
            "write route is not on the map service allowlist",
        )),
    }
}

fn validate_write_delete(
    segs: &[&str],
    raw_body: &[u8],
) -> Result<ValidatedUpstream, ProxyPolicyError> {
    match segs {
        ["api", "projects", slug, "repos", repo, "room", "desks"]
            if valid_slug(slug) && valid_slug(repo) =>
        {
            let payload: DeskDeletePayload = serde_json::from_slice(raw_body).map_err(|_| {
                ProxyPolicyError::new(
                    400,
                    "INVALID_PAYLOAD",
                    "desk release body must be a JSON object with a single 'piece' string",
                )
            })?;
            if !valid_piece_id(&payload.piece) {
                return Err(ProxyPolicyError::new(
                    400,
                    "INVALID_PAYLOAD",
                    "desk release requires a valid piece id",
                ));
            }
            let clean = serde_json::to_string(&payload).map_err(|_| {
                ProxyPolicyError::new(400, "INVALID_PAYLOAD", "cannot serialize desk release")
            })?;
            Ok(ValidatedUpstream {
                path_and_query: format!("/api/projects/{slug}/repos/{repo}/room/desks"),
                requires_allow_writes: false,
                outbound_body: Some(clean),
            })
        }
        _ => Err(ProxyPolicyError::new(
            404,
            "ROUTE_NOT_ALLOWED",
            "delete route is not on the map service allowlist",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn read_allowlist_and_exact_map_shapes() {
        assert_eq!(
            validate_proxy_request(ProxyMethod::Read, "api/projects", None, b"")
                .unwrap()
                .path_and_query,
            "/api/projects"
        );
        assert_eq!(
            validate_proxy_request(ProxyMethod::Read, "api/projects/demo-app", None, b"")
                .unwrap()
                .path_and_query,
            "/api/projects/demo-app"
        );
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::Read,
                "api/projects/demo-app/repos/core/room",
                Some(&format!("at={SHA}")),
                b""
            )
            .unwrap()
            .path_and_query,
            format!("/api/projects/demo-app/repos/core/room?at={SHA}")
        );
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::Read,
                "api/projects/demo-app/search",
                Some("q=round%20table"),
                b""
            )
            .unwrap()
            .path_and_query,
            "/api/projects/demo-app/search?q=round%20table"
        );
        assert_eq!(
            validate_proxy_request(ProxyMethod::Read, "maps/index.json", None, b"")
                .unwrap()
                .path_and_query,
            "/maps/index.json"
        );
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::Read,
                "maps/projects/demo-app/core/systemview.json",
                None,
                b""
            )
            .unwrap()
            .path_and_query,
            "/maps/projects/demo-app/core/systemview.json"
        );
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::Read,
                &format!("maps/projects/demo-app/core/at/{SHA}/grid.json"),
                None,
                b""
            )
            .unwrap()
            .path_and_query,
            format!("/maps/projects/demo-app/core/at/{SHA}/grid.json")
        );

        // Arbitrary loose files under /maps/ are strictly rejected.
        assert_eq!(
            validate_proxy_request(ProxyMethod::Read, "maps/loose/foo.json", None, b"")
                .unwrap_err()
                .status,
            404
        );
        assert_eq!(
            validate_proxy_request(ProxyMethod::Read, "maps/secret.txt", None, b"")
                .unwrap_err()
                .status,
            404
        );
        // Traversal, double encoding, backslash, unknown query keys rejected.
        assert!(validate_proxy_request(ProxyMethod::Read, "maps/projects/../etc/passwd", None, b"").is_err());
        assert!(validate_proxy_request(ProxyMethod::Read, "maps/projects/%2e%2e/x/a.json", None, b"").is_err());
        assert!(validate_proxy_request(ProxyMethod::Read, "maps/projects/%252e%252e/x/a.json", None, b"").is_err());
        assert!(validate_proxy_request(ProxyMethod::Read, "api/projects/demo/repos/core/room", Some("foo=bar"), b"").is_err());
        assert!(validate_proxy_request(ProxyMethod::Read, "api/projects/demo/repos/core/room", Some("at=short"), b"").is_err());
    }

    #[test]
    fn write_allowlist_desk_validation_and_exclusions() {
        // Desk placement allowed with allow_writes=false and re-serialized cleanly.
        let place = validate_proxy_request(
            ProxyMethod::WritePost,
            "api/projects/demo/repos/core/room/desks",
            None,
            br#"{"piece":"system:core/api:a","x":3.5,"z":2.25,"yaw":90.0}"#,
        )
        .unwrap();
        assert!(!place.requires_allow_writes);
        assert_eq!(
            place.outbound_body.as_deref(),
            Some(r#"{"piece":"system:core/api:a","x":3.5,"z":2.25,"yaw":90.0}"#)
        );

        // Unknown keys or non-finite numbers rejected with 400.
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::WritePost,
                "api/projects/demo/repos/core/room/desks",
                None,
                br#"{"piece":"a","x":1.0,"z":2.0,"extra":1}"#,
            )
            .unwrap_err()
            .status,
            400
        );
        assert_eq!(
            validate_proxy_request(
                ProxyMethod::WritePost,
                "api/projects/demo/repos/core/room/desks",
                None,
                br#"{"piece":"a\nb","x":1.0,"z":2.0}"#,
            )
            .unwrap_err()
            .status,
            400
        );

        // Desk release allowed with allow_writes=false.
        let del = validate_proxy_request(
            ProxyMethod::WriteDelete,
            "api/projects/demo/repos/core/room/desks",
            None,
            br#"{"piece":"system:core/api:a"}"#,
        )
        .unwrap();
        assert!(!del.requires_allow_writes);
        assert_eq!(del.outbound_body.as_deref(), Some(r#"{"piece":"system:core/api:a"}"#));

        // Opt-in rebuild routes always forward strictly `{}` regardless of caller body.
        let gen_req = validate_proxy_request(
            ProxyMethod::WritePost,
            "api/projects/demo/repos/core/generate",
            None,
            br#"{"ignored":"payload"}"#,
        )
        .unwrap();
        assert!(gen_req.requires_allow_writes);
        assert_eq!(gen_req.outbound_body.as_deref(), Some("{}"));

        let cm = validate_proxy_request(
            ProxyMethod::WritePost,
            &format!("api/projects/demo/repos/core/commits/{SHA}/maps"),
            None,
            b"junk",
        )
        .unwrap();
        assert!(cm.requires_allow_writes);
        assert_eq!(cm.outbound_body.as_deref(), Some("{}"));

        let fl = validate_proxy_request(
            ProxyMethod::WritePost,
            "api/projects/demo/flush",
            None,
            b"junk",
        )
        .unwrap();
        assert!(fl.requires_allow_writes);
        assert_eq!(fl.outbound_body.as_deref(), Some("{}"));

        // Explicitly excluded routes return 404 in every configuration.
        for bad in [
            "api/projects/demo/repos/core/run",
            "api/projects",
            "api/projects/demo/folders",
        ] {
            assert_eq!(
                validate_proxy_request(ProxyMethod::WritePost, bad, None, b"{}")
                    .unwrap_err()
                    .status,
                404,
                "POST {bad} must be 404"
            );
        }
        for bad in ["api/projects/demo", "api/projects/demo/folders"] {
            assert_eq!(
                validate_proxy_request(ProxyMethod::WriteDelete, bad, None, b"{}")
                    .unwrap_err()
                    .status,
                404,
                "DELETE {bad} must be 404"
            );
        }
    }

    #[test]
    fn port_and_server_header_guards() {
        assert_eq!(validate_service_port(8151, &[8318]).unwrap(), 8151);
        for &reserved in RESERVED_PIONEER_PORTS {
            assert_eq!(
                validate_service_port(reserved, &[]).unwrap_err().code,
                "INVALID_SERVICE_PORT"
            );
        }
        assert_eq!(
            validate_service_port(80, &[]).unwrap_err().code,
            "INVALID_SERVICE_PORT"
        );
        assert_eq!(
            validate_service_port(9999, &[9999]).unwrap_err().code,
            "INVALID_SERVICE_PORT"
        );
        assert!(is_recognised_server_header(Some("spike-service Python/3.12")));
        assert!(is_recognised_server_header(Some("spike-service")));
        assert!(!is_recognised_server_header(Some("nginx/1.25")));
        assert!(!is_recognised_server_header(None));
    }
}
