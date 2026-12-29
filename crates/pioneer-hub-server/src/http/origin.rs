//! Reject foreign browser requests before extraction or mutation. This is not
//! authentication: local tools can omit Origin and still use the Hub API.
use axum::{
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

#[derive(Clone)]
pub(super) struct Loopback([String; 3], bool, bool);

impl Loopback {
    pub(super) fn new(port: u16, priority: bool, workflow: bool) -> Self {
        Self(
            ["127.0.0.1", "localhost", "[::1]"].map(|host| format!("{host}:{port}")),
            priority,
            workflow,
        )
    }

    fn allowed(&self, value: &[u8]) -> bool {
        self.0.iter().any(|host| host.as_bytes() == value)
    }

    fn accepts(&self, req: &Request) -> bool {
        let mut hosts = req.headers().get_all(header::HOST).iter();
        if hosts.next().is_some_and(|h| !self.allowed(h.as_bytes())) || hosts.next().is_some() {
            return false;
        }
        if req
            .uri()
            .authority()
            .is_some_and(|a| !self.allowed(a.as_str().as_bytes()))
        {
            return false;
        }
        let mut origins = req.headers().get_all(header::ORIGIN).iter();
        let Some(origin) = origins.next() else {
            return true;
        };
        origins.next().is_none()
            && origin
                .as_bytes()
                .strip_prefix(b"http://")
                .is_some_and(|s| self.allowed(s))
    }
}

pub(super) async fn guard(State(policy): State<Loopback>, req: Request, next: Next) -> Response {
    let workflow = (cfg!(feature = "release_completion")
        && req.uri().path().starts_with("/api/releases/")
        && req.uri().path().ends_with("/status"))
        || policy.2 && req.uri().path().starts_with("/api/workflow");
    let deny =
        workflow && (req.method() == Method::OPTIONS || !req.headers().contains_key(header::HOST));
    let priority = workflow || policy.1 && req.uri().path().starts_with("/api/priorities");
    let cross_origin = priority
        && req.headers().get(header::ORIGIN).is_some_and(|value| {
            value.as_bytes().strip_prefix(b"http://")
                != req.headers().get(header::HOST).map(|h| h.as_bytes())
        });
    let mut response = if deny || cross_origin || !policy.accepts(&req) {
        StatusCode::FORBIDDEN.into_response()
    } else {
        let origin = req.headers().get(header::ORIGIN).cloned();
        let mut response = if req.method() == Method::OPTIONS
            && origin.is_some()
            && req
                .headers()
                .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
        {
            (
                StatusCode::NO_CONTENT,
                [
                    (
                        header::ACCESS_CONTROL_ALLOW_METHODS,
                        "GET, POST, PATCH, OPTIONS",
                    ),
                    (
                        header::ACCESS_CONTROL_ALLOW_HEADERS,
                        "Content-Type, Authorization, If-Match",
                    ),
                ],
            )
                .into_response()
        } else {
            next.run(req).await
        };
        if let Some(origin) = origin.filter(|_| !priority) {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
        response
    };
    deny_framing(response.headers_mut());
    if priority {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Origin"));
    response
}

fn deny_framing(headers: &mut axum::http::HeaderMap) {
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    const DENY: &str = "frame-ancestors 'none'";
    // Preserve route-specific restrictions, especially the figure sandbox.
    if let Some(existing) = headers.get_mut(header::CONTENT_SECURITY_POLICY)
        && let Ok(policy) = existing.to_str()
    {
        if let Some(rule) = policy.split(';').find(|rule| {
            rule.split_ascii_whitespace()
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
        }) {
            if rule.trim().eq_ignore_ascii_case(DENY) {
                return;
            }
            // A duplicate directive in one policy would be ignored. Enforce
            // a separate restrictive policy alongside the existing one.
        } else if let Ok(value) = HeaderValue::from_str(&format!("{policy}; {DENY}")) {
            *existing = value;
            return;
        }
    }
    headers.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DENY),
    );
}
