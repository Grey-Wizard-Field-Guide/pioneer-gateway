use super::*;
use serde_json::{Value, json};
const PLAN: &str = "doc-plan";
async fn request(
    app: &Router,
    id: &str,
    change: Option<Value>,
    tag: Option<&str>,
) -> (u16, String, Value) {
    let mut r = Request::builder().uri(format!("/api/docs/{id}?project=pioneer"));
    if let Some(t) = tag {
        r = r.header(header::IF_MATCH, t)
    }
    let req = if let Some(mut value) = change {
        value["project_id"] = json!("pioneer");
        r.method(Method::PATCH)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
    } else {
        r.body(Body::empty())
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status().as_u16();
    let etag = res
        .headers()
        .get(header::ETAG)
        .map(|x| x.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (
        code,
        etag,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    )
}
#[tokio::test]
async fn lifecycle() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    seed_pioneer_0_1_0(&data).unwrap();
    let project = data.join("projects/pioneer");
    let cfg = setup_mock_live_env(&root.path().join("live"));
    let open = || {
        router(
            HubState::open_with_options(
                &data,
                PROJECTION_SCHEMA_VERSION,
                cfg.clone(),
                Arc::new(FixedClock(FIXED_TS.into())),
            )
            .unwrap()
            .0,
        )
    };
    let mut app = open();
    let (_, mut token, base) = request(&app, PLAN, None, None).await;
    let archive = json!({"status":"archived","reason":"Sprint complete","by":"reviewer"});
    let result = request(&app, PLAN, Some(archive.clone()), None).await;
    if !cfg!(feature = "doc_archive") {
        assert_eq!(result.0, 405);
        assert!(token.is_empty());
        return;
    }
    assert_eq!(result.0, 428);
    assert_eq!(
        request(&app, PLAN, Some(archive.clone()), Some("*"))
            .await
            .0,
        400
    );
    let seq = || EventLog::open(&project).unwrap().last_seq().unwrap();
    for status in ["archived", "active", "superseded", "active", "archived"] {
        let change = if status == "archived" {
            archive.clone()
        } else {
            json!({"status":status})
        };
        let before = seq();
        let (code, next, v) = request(&app, PLAN, Some(change.clone()), Some(&token)).await;
        assert_eq!(code, 200, "{v}");
        assert_ne!(token, next);
        assert_eq!(v["data"]["doc"]["version"]["status"], status);
        assert!(v["data"]["doc"]["archived_at"].is_null());
        assert_eq!(
            v["data"]["content_markdown"],
            base["data"]["content_markdown"]
        );
        assert_eq!(
            request(&app, PLAN, Some(change.clone()), Some(&token))
                .await
                .0,
            412
        );
        assert_eq!(request(&app, PLAN, Some(change), Some(&next)).await.0, 200);
        assert_eq!(seq(), before + 1);
        drop(app);
        for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
            let p = project.join(name);
            if p.exists() {
                fs::remove_file(p).unwrap()
            }
        }
        app = open();
        assert_eq!(
            request(&app, PLAN, None, None).await,
            (200, next.clone(), v)
        );
        let docs: ApiEnvelope<Vec<Doc>> = get_json(&app, "/api/docs?project=pioneer").await;
        assert!(docs.data.iter().any(|d| d.id.as_str() == PLAN));
        token = next;
    }
    let _: ApiEnvelope<DocContentView> = send_json(
        &app,
        Method::POST,
        "/api/docs",
        &RegisterDocRequest {
            project_id: ProjectId::new("pioneer"),
            id: Some(DocId::new("doc-spec")),
            target: DocTarget::Story(StoryId::new("story-plugins")),
            kind: DocKind::Spec,
            title: "Current spec".into(),
            summary: "Current spec".into(),
            location: DocLocation::File {
                path: "docs/spec-b.md".into(),
                sha256: String::new(),
            },
            content_markdown: Some("# Current spec".into()),
            grounds: vec![],
            supersedes: None,
            by: "test".into(),
        },
        StatusCode::CREATED,
    )
    .await;
    let before = seq();
    let (code, _, conflict) =
        request(&app, PLAN, Some(json!({"status":"active"})), Some(&token)).await;
    assert_eq!(code, 409);
    assert_eq!(conflict["current_doc_id"], "doc-spec");
    assert_eq!(seq(), before);
}

#[cfg(feature = "doc_archive")]
#[tokio::test]
async fn reciprocal_link_is_replayable_and_blocks_restore() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    seed_pioneer_0_1_0(&data).unwrap();
    let cfg = setup_mock_live_env(&root.path().join("live"));
    let open = || {
        router(
            HubState::open_with_options(
                &data,
                PROJECTION_SCHEMA_VERSION,
                cfg.clone(),
                Arc::new(FixedClock(FIXED_TS.into())),
            )
            .unwrap()
            .0,
        )
    };
    let app = open();
    let a = "doc-plugins";
    let b = "doc-cli";
    let (_, token, _) = request(&app, a, None, None).await;
    let replace = |id: &str| Some(json!({"status":"superseded","superseded_by":id}));
    assert_eq!(request(&app, a, replace(a), Some(&token)).await.0, 409);
    assert_eq!(
        request(&app, a, replace("missing"), Some(&token)).await.0,
        400
    );
    let (code, after, body) = request(&app, a, replace(b), Some(&token)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["data"]["superseded_by"], b);
    drop(app);
    let project = data.join("projects/pioneer");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let file = project.join(name);
        if file.exists() {
            fs::remove_file(file).unwrap()
        }
    }
    let app = open();
    assert_eq!(
        request(&app, a, None, None).await,
        (200, after.clone(), body)
    );
    let (_, newer, newdoc) = request(&app, b, None, None).await;
    assert_eq!(newdoc["data"]["doc"]["version"]["supersedes"], a);
    assert_eq!(request(&app, b, replace(a), Some(&newer)).await.0, 409);
    let (code, _, err) = request(&app, a, Some(json!({"status":"active"})), Some(&after)).await;
    assert_eq!(code, 409);
    assert_eq!(err["current_doc_id"], b);
}
