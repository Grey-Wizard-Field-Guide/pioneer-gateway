//! Published together with the project dataset under ProjectEntry::inner.
//! A reader clones three Arcs, then computes the graph without either lock.
use super::*;

pub(in crate::http) struct Cache {
    pub(super) ratings: Arc<Ratings>,
    pub(super) seq: usize,
    pub(super) history: graph::History,
    pub(super) data: Arc<DataSet>,
    stamp: Option<store::Stamp>,
}
fn inputs(ds: &DataSet) -> Arc<DataSet> {
    Arc::new(DataSet {
        stories: ds.stories.clone(),
        epics: ds.epics.clone(),
        ..Default::default()
    })
}

impl HubState {
    pub(in crate::http) fn prepare_priorities(
        &self,
        mut handle: ProjectHandle,
    ) -> Result<ProjectHandle, ServerError> {
        if self.ranking.is_some() {
            if let Err(e) = handle.load_priorities() {
                tracing::error!(%e, "New project ranking unavailable until restart");
            }
        }
        Ok(handle)
    }
}
impl ProjectHandle {
    pub(super) fn load_priorities(&mut self) -> Result<(), ServerError> {
        self.priorities = None;
        let p = self
            .dataset
            .projects
            .first()
            .ok_or_else(|| ServerError::Projection("Missing project".into()))?
            .id
            .as_str();
        let stamp = store::stamp(&self.project_dir)?;
        let (seq, ratings) = store::read(&self.project_dir, p)?;
        let ratings = Arc::new(store::rebuild(&self.project_dir, &ratings)?);
        let mut history = graph::History::default();
        history.apply(&self.log.read_all()?, p)?;
        self.priorities = Some(Cache {
            ratings,
            seq,
            history,
            data: inputs(&self.dataset),
            stamp,
        });
        Ok(())
    }
    pub(in crate::http) fn sync_priorities(&mut self, changed: bool) -> Result<(), ServerError> {
        if changed || self.current_ratings().is_err() {
            self.load_priorities()?
        }
        Ok(())
    }
    pub(in crate::http) fn advance_priorities(&mut self, events: &[EventRecord]) {
        let Some(cache) = &mut self.priorities else {
            return;
        };
        let Some(project) = self.dataset.projects.first() else {
            self.priorities = None;
            return;
        };
        let p = project.id.as_str();
        if let Err(err) = cache.history.apply(events, p) {
            tracing::error!(%err,"Priorities unavailable until reconciliation");
            self.priorities = None;
            return;
        }
        if events.iter().any(|e| {
            matches!(
                e.payload,
                pioneer_hub_contract::EventPayload::Node {
                    kind: EntityKind::Story | EntityKind::Epic,
                    ..
                }
            )
        }) {
            cache.data = inputs(&self.dataset);
        }
    }
    pub(super) fn current_ratings(&self) -> Result<&Cache, StatusCode> {
        let cache = self.priorities.as_ref().ok_or(DOWN)?;
        // Out-of-band changes require explicit reconciliation. Never consume
        // an unvalidated tail, or overwrite a corrupt log on the next PATCH.
        if store::stamp(&self.project_dir).map_err(|_| DOWN)? != cache.stamp {
            return Err(DOWN);
        }
        Ok(cache)
    }
    pub(super) fn save_rating(&mut self, e: Event) -> Result<Arc<Ratings>, StatusCode> {
        let mut cache = self.priorities.take().ok_or(DOWN)?;
        let dir = &self.project_dir;
        // If durable append or projection fails, the snapshot stays unavailable
        // until sync_all or a restart rebuilds it from the authoritative log.
        store::append(dir, &e).map_err(|_| DOWN)?;
        store::project(dir, &e).map_err(|_| DOWN)?;
        cache.stamp = store::stamp(dir).map_err(|_| DOWN)?;
        cache.seq = e.seq;
        Arc::make_mut(&mut cache.ratings).insert((e.kind.clone(), e.id.clone()), e);
        let ratings = cache.ratings.clone();
        self.priorities = Some(cache);
        Ok(ratings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tower::ServiceExt;

    async fn data(response: Response) -> Value {
        assert_eq!(response.status(), 200);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()["data"].take()
    }

    #[tokio::test]
    async fn polling_without_writer_or_event_files_and_incremental_updates() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        crate::seed::seed_pioneer_0_1_0(d).unwrap();
        let config = d.join("config");
        let key = "fixture-only-not-a-real-credential-99";
        fs::write(
            &config,
            json!([{"project_id":"pioneer","key":key,"goals":{"g":"Goal"}}]).to_string(),
        )
        .unwrap();
        for (path, mode) in [(d, 0o700), (&config, 0o600)] {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let load = || {
            let (mut state, _) = HubState::open(d, LiveProbeConfig::default()).unwrap();
            state.enable_ranking(Some(config.clone())).unwrap();
            state
        };
        let s = load();
        let entry = s.find_project_entry(&ProjectId::new("pioneer")).unwrap();
        let (id, root) = {
            let h = entry.inner.read().unwrap();
            (h.dataset.stories[0].id.clone(), h.project_dir.clone())
        };
        let app = router(s.clone());
        let detail = format!("/api/priorities/story/{id}?project=pioneer");
        let get = |path: &str| {
            app.clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
        };
        let before = data(get(&detail).await.unwrap()).await;
        let req = serde_json::from_value(
            json!({"project_id":"pioneer","blocked_reason":"Fixture hold","by":"planner"}),
        )
        .unwrap();
        s.commit_project_mutation(&ProjectId::new("pioneer"), |pid, ds, last, ts| {
            build_update_story(pid, &id, req, ds, last, ts)
        })
        .unwrap();
        let held = data(get(&detail).await.unwrap()).await;
        assert_eq!(held["history"]["blocked_reason"]["by"], "planner");
        assert_eq!(before["rating_etag"], held["rating_etag"]);
        let patch = Request::patch(format!("/api/priorities/story/{id}"))
            .extension(ConnectInfo(
                "127.0.0.1:30000".parse::<SocketAddr>().unwrap(),
            ))
            .header("host", "localhost:8450")
            .header("origin", "http://localhost:8450")
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty")
            .header("authorization", format!("Bearer {key}"))
            .header("if-match", held["rating_etag"].as_str().unwrap())
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"project_id":"pioneer","by":"tester","goal_id":"g","value":3,"ease":2})
                    .to_string(),
            ))
            .unwrap();
        let saved = data(app.clone().oneshot(patch).await.unwrap()).await;
        assert_eq!(saved["rating"]["value"], 3);
        assert_ne!(saved["rating_etag"], held["rating_etag"]);
        let segment = root.join("events-0001.jsonl");
        let backup = root.join("saved");
        fs::rename(&segment, &backup).unwrap();
        fs::write(&segment, "not valid JSON\n").unwrap();
        // A separate thread owns the write mutex. A regression times out rather than deadlocking the test.
        let (ready, wait) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard = entry.write_lock.lock().unwrap();
            ready.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        wait.recv().unwrap();
        for _ in 0..3 {
            let response = tokio::time::timeout(Duration::from_secs(2), get(&detail))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(data(response).await, saved);
            assert_eq!(
                get("/api/priorities?project=pioneer")
                    .await
                    .unwrap()
                    .status(),
                200
            );
        }
        release.send(()).unwrap();
        worker.join().unwrap();
        fs::rename(&backup, &segment).unwrap();
        drop(app);
        drop(s);
        fs::remove_file(root.join("index.sqlite")).unwrap();
        let s = load();
        let get = || router(s.clone()).oneshot(Request::get(&detail).body(Body::empty()).unwrap());
        assert_eq!(data(get().await.unwrap()).await, saved);
        fs::write(root.join("priorities.jsonl"), "broken").unwrap();
        assert_eq!(get().await.unwrap().status(), DOWN);
        assert!(s.sync_all().is_err());
        assert_eq!(get().await.unwrap().status(), DOWN);
        drop(s);
        let (mut cold, _) = HubState::open(d, LiveProbeConfig::default()).unwrap();
        cold.enable_ranking(Some(config)).unwrap();
        assert_eq!(
            router(cold)
                .oneshot(Request::get(&detail).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            DOWN
        );
    }
}
