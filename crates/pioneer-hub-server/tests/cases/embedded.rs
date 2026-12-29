use super::*;
use pioneer_hub_server::error::ServerError;
use pioneer_hub_server::http::embedded_router;

#[tokio::test]
async fn embedded_router_omits_cors_and_preflight_and_redirects_and_serves_static_safely() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let static_dir = dir.path().join("dist");
    let outside_file = dir.path().join("secret.txt");
    let live_cfg = setup_mock_live_env(&dir.path().join("live"));

    seed_pioneer_0_1_0(&data_dir).unwrap();
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(&outside_file, "top-secret").unwrap();
    fs::write(static_dir.join("index.html"), "<!doctype html><div id=\"app\"></div>").unwrap();
    fs::write(static_dir.join("boot.js"), "console.log('boot');").unwrap();
    fs::write(static_dir.join("styles.css"), "body{}").unwrap();
    fs::write(static_dir.join("pioneer_hub_ui.js"), "export default function(){}").unwrap();
    fs::write(static_dir.join("pioneer_hub_ui_bg.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(static_dir.join("priority.js"), "export {}").unwrap();
    fs::write(static_dir.join("clarity.js"), "export {}").unwrap();
    fs::write(static_dir.join("access.js"), "export {}").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_file, static_dir.join("escape.txt")).unwrap();

    let (state, _) = HubState::open(&data_dir, live_cfg.clone()).unwrap();

    // Unconditional dual-lock: opening a second HubState on the same data_dir fails with ServerError::Locked.
    match HubState::open(&data_dir, live_cfg.clone()) {
        Err(ServerError::Locked { owner_summary }) => {
            assert!(owner_summary.contains("pid="), "{owner_summary}");
        }
        Ok(_) => panic!("expected second HubState::open to fail with ServerError::Locked"),
        Err(other) => panic!("expected ServerError::Locked, got {other:?}"),
    }

    let app = embedded_router(state, Some(static_dir));

    // Embedded router serves index.html on `/` and static assets cleanly with zero redirects and zero CORS headers.
    for path in [
        "/",
        "/boot.js",
        "/styles.css",
        "/pioneer_hub_ui.js",
        "/pioneer_hub_ui_bg.wasm",
        "/priority.js",
        "/clarity.js",
        "/access.js",
        "/api/health",
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::ORIGIN, "http://127.0.0.1:8318")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "GET {path}");
        assert!(!resp.status().is_redirection(), "redirect on {path}");
        assert!(
            !resp
                .headers()
                .keys()
                .any(|k| k.as_str().starts_with("access-control-")),
            "unexpected CORS header on {path}: {:?}",
            resp.headers()
        );
    }

    // OPTIONS is NOT answered with 204 and emits zero Access-Control-* headers.
    for path in ["/api/health", "/api/stories/story-jobs", "/"] {
        let req = Request::builder()
            .method(Method::OPTIONS)
            .uri(path)
            .header(header::ORIGIN, "http://127.0.0.1:8318")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "PATCH")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_ne!(resp.status(), StatusCode::NO_CONTENT, "OPTIONS {path}");
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "OPTIONS {path}");
        assert!(
            !resp
                .headers()
                .keys()
                .any(|k| k.as_str().starts_with("access-control-")),
            "unexpected CORS header on OPTIONS {path}"
        );
    }

    // Path traversal and symlinks outside static_dir are rejected with 404.
    for bad in ["/../secret.txt", "/escape.txt"] {
        let (status, _) = get_bytes(&app, bad).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "expected 404 for {bad}");
    }

    // figures::content preserves sandbox + nosniff headers unchanged.
    #[cfg(feature = "diagrams")]
    {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0 0L5 5"/></svg>"#;
        let upload = serde_json::json!({
            "project_id": "pioneer",
            "doc_id": "doc-plan",
            "title": "Line",
            "by": "test",
            "content_base64": STANDARD.encode(svg),
        });
        let (code, body) = send_json_bytes(&app, Method::POST, "/api/assets", &upload).await;
        assert!(code.is_success(), "{code}");
        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let sha = data["data"]["sha256"].as_str().unwrap();
        let req = Request::get(format!("/api/assets/{sha}/content?project=pioneer"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            resp.headers()[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; sandbox"
        );
    }

    // Dropping the router (holding the last HubState clone) releases the dual-lock.
    drop(app);
    let (_reopened, _) = HubState::open(&data_dir, live_cfg).unwrap();
}

#[tokio::test]
async fn fresh_hub_starts_empty_with_zero_projects() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("fresh-hub-data");
    let (state, reports) = HubState::open(&data_dir, LiveProbeConfig::default()).unwrap();
    assert!(reports.is_empty(), "expected no synced projects on first open");
    assert!(
        state.project_briefs().is_empty(),
        "expected 0 projects on first open without explicit seeding"
    );
    assert!(
        !data_dir.join("projects").exists(),
        "first open must not auto-create seeded project folders"
    );

    let app = embedded_router(state, None);
    let projects: ApiEnvelope<Vec<Project>> = get_json(&app, "/api/projects").await;
    assert!(
        projects.data.is_empty(),
        "GET /api/projects on a fresh Hub must return 0 projects"
    );
}
