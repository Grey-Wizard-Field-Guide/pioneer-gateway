use super::*;
use pioneer_hub_server::http::router_on_port;
use serde_json::json;

fn fixture() -> (tempfile::TempDir, Router, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    seed_pioneer_0_1_0(&data).unwrap();
    let live = setup_mock_live_env(&dir.path().join("live"));
    let (state, _) = HubState::open(&data, live).unwrap();
    #[cfg(feature = "priority_ranking")]
    let state = {
        let mut enabled = state;
        enabled.enable_ranking(None).unwrap();
        enabled
    };
    let assets = dir.path().join("assets");
    fs::create_dir(&assets).unwrap();
    fs::write(assets.join("index.html"), "Hub").unwrap();
    (
        dir,
        router_on_port(state, Some(assets), 8572),
        data.join("projects/pioneer/events-0001.jsonl"),
    )
}

fn request(method: &str, id: &str) -> http::request::Builder {
    let path = match method {
        "POST" => "/api/tasks",
        "PATCH" | "OPTIONS" => "/api/stories/story-jobs",
        "HEAD" => "/index.html",
        _ => "/api/health",
    };
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if method == "OPTIONS" {
        req = req
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "PATCH")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "content-type, authorization, if-match",
            );
    }
    req.header(header::HOST, id)
}

fn payload(method: &str, i: usize) -> Body {
    match method {
        "POST" => Body::from(json!({"project_id":"pioneer","story_id":"story-jobs","title":format!("Task {i}"),"by":"test"}).to_string()),
        "PATCH" => Body::from(json!({"project_id":"pioneer","summary":format!("Change {i}"),"by":"test"}).to_string()),
        _ => Body::empty(),
    }
}

async fn forbidden(app: &Router, req: Request<Body>) {
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_framing(resp.headers());
    assert!(
        !resp
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("access-control-allow-"))
    );
    assert_eq!(resp.headers()[header::VARY], "Origin");
}

#[tokio::test]
async fn reject_foreign_or_ambiguous_requests_before_writing() {
    let (_dir, app, log) = fixture();
    let before = fs::read(&log).unwrap();
    let host = "127.0.0.1:8572";
    for method in ["GET", "HEAD", "POST", "PATCH", "PUT", "DELETE", "OPTIONS"] {
        for bad in [
            "https://evil.example",
            "null",
            "http://127.0.0.1:9999",
            "http://localhost:3000",
            "http://127.0.0.1:8572.evil.example",
            "http://localhost:8572@evil.example",
            "https://127.0.0.1:8572",
            "http://localhost:8572/",
            "http://localhost:8572, http://localhost:8572",
            "",
            "http://[::1]:8573",
        ] {
            forbidden(
                &app,
                request(method, host)
                    .header(header::ORIGIN, bad)
                    .body(payload(method, 0))
                    .unwrap(),
            )
            .await;
        }
        for bad in [
            "evil.example:8572",
            "localhost:8573",
            "localhost:8572.evil.example",
        ] {
            forbidden(&app, request(method, bad).body(payload(method, 0)).unwrap()).await;
        }
        forbidden(
            &app,
            request(method, host)
                .header(header::HOST, host)
                .body(payload(method, 0))
                .unwrap(),
        )
        .await;
        forbidden(
            &app,
            request(method, host)
                .header(header::ORIGIN, "http://localhost:8572")
                .header(header::ORIGIN, "http://localhost:8572")
                .body(payload(method, 0))
                .unwrap(),
        )
        .await;
    }
    forbidden(
        &app,
        request("GET", host)
            .header(header::ORIGIN, &b"http://localhost:8572\xff"[..])
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    forbidden(
        &app,
        Request::get("http://evil.example:8572/api/health")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    forbidden(
        &app,
        Request::get("/unknown")
            .header(header::ORIGIN, "null")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(fs::read(log).unwrap(), before);
}

#[tokio::test]
async fn allow_exact_bound_origins_and_originless_clients() {
    let (_dir, app, log) = fixture();
    for (i, host) in [
        "127.0.0.1:8572",
        "localhost:8572",
        "[::1]:8572",
        "localhost:8572",
    ]
    .into_iter()
    .enumerate()
    {
        let origin = format!("http://{host}");
        for method in ["GET", "HEAD", "POST", "PATCH", "OPTIONS"] {
            if method == "OPTIONS" && i == 3 {
                continue;
            }
            let before = count_jsonl_lines(&log);
            let mut req = request(method, host);
            if i != 3 {
                req = req.header(header::ORIGIN, &origin);
            }
            let resp = app
                .clone()
                .oneshot(req.body(payload(method, i)).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                match method {
                    "POST" => 201,
                    "OPTIONS" => 204,
                    _ => 200,
                },
                "{method} {host}"
            );
            let h = resp.headers();
            assert_eq!(h[header::VARY], "Origin");
            assert_eq!(
                h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .map(|x| x.to_str().unwrap()),
                (i != 3).then_some(origin.as_str())
            );
            if method == "OPTIONS" {
                assert_eq!(
                    h[header::ACCESS_CONTROL_ALLOW_METHODS],
                    "GET, POST, PATCH, OPTIONS"
                );
                assert_eq!(
                    h[header::ACCESS_CONTROL_ALLOW_HEADERS],
                    "Content-Type, Authorization, If-Match"
                );
            }
            assert_eq!(
                count_jsonl_lines(&log) > before,
                matches!(method, "POST" | "PATCH")
            );
        }
    }
}

fn assert_framing(headers: &http::HeaderMap) {
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .split(';')
            .any(|rule| rule.trim() == "frame-ancestors 'none'")
    );
}

#[tokio::test]
async fn deny_framing_on_pages_and_api() {
    let (_dir, app, _) = fixture();
    for path in [
        "/",
        "/api/health",
        #[cfg(feature = "priority_ranking")]
        "/api/priorities?project=pioneer",
    ] {
        let req = Request::get(path)
            .header(header::HOST, "localhost:8572")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_framing(response.headers());
    }
}

#[cfg(feature = "diagrams")]
#[tokio::test]
async fn framing_keeps_figure_sandbox() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (_dir, app, _) = fixture();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0 0L5 5"/></svg>"#;
    let upload = json!({"project_id":"pioneer","doc_id":"doc-plan",
        "title":"Line","by":"test","content_base64":STANDARD.encode(svg)});
    let (code, body) = send_json_bytes(&app, Method::POST, "/api/assets", &upload).await;
    assert!(code.is_success(), "{code}");
    let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let sha = data["data"]["sha256"].as_str().unwrap();
    let req = Request::get(format!("/api/assets/{sha}/content?project=pioneer"))
        .header(header::HOST, "localhost:8572")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_framing(response.headers());
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        "default-src 'none'; style-src 'unsafe-inline'; sandbox; frame-ancestors 'none'"
    );
}
