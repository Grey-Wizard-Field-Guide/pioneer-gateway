use super::*;

fn fields(v: &Value, allowed: &str) -> Result<()> {
    for k in v
        .as_object()
        .ok_or_else(|| bad("Expected an object"))?
        .keys()
    {
        if !allowed.split_whitespace().any(|a| a == k) {
            return Err(bad(&format!("Unknown field {k}")));
        }
    }
    Ok(())
}
fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| safe(s))
        .ok_or_else(|| bad(&format!("Check {k}")))
}
fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|e| bad(&e.to_string()))
}
fn outcome(s: &str) -> Result<()> {
    if !safe(s)
        || s.chars().count() > 240
        || s.split_whitespace().any(|t| {
            t.starts_with("APR-") || t.len() >= 8 && t.bytes().all(|c| c.is_ascii_hexdigit())
        })
        || [". ", "! ", "? "].iter().any(|d| s.contains(d))
    {
        return Err(bad(
            "Describe one outcome in one sentence. Put references in delivery notes.",
        ));
    }
    Ok(())
}
fn reported_by<'a>(s: &HubState, p: &str, raw: &'a Value) -> Result<&'a str> {
    let by = text(raw, "by")?;
    if s.policy(p)
        .is_some_and(|a| a.owner.trim().to_lowercase() == by.trim().to_lowercase())
    {
        return Err(bad(
            "Use a distinct reported name. The operator name is reserved.",
        ));
    }
    Ok(by)
}
#[cfg(test)]
thread_local! {static FAIL_PROJECTION: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};}
fn save(
    h: &mut ProjectHandle,
    ds: &DataSet,
    events: &[EventRecord],
    mut row: Value,
) -> Result<Value> {
    validate_dataset(ds)?;
    row["seq"] = json!(h.workflow.len() + 1);
    journal::commit(&h.log, events, &row, 0)?;
    let mut project = || -> Result<()> {
        if !events.is_empty() {
            h.projection.apply_events(events)?;
        }
        #[cfg(test)]
        if FAIL_PROJECTION.replace(false) {
            return Err(ServerError::Projection("injected failure".into()));
        }
        if !events.is_empty() {
            h.dataset = h.projection.load_dataset()?;
            h.advance_priorities(events);
        }
        Ok(())
    };
    project().map_err(|e| {
        tracing::error!(%e,"Workflow committed but projection failed");
        ServerError::Projection("Committed. Stop writes and restart Hub to reconcile.".into())
    })?;
    h.workflow.push(row.clone());
    journal::clear(&h.project_dir)?;
    Ok(row)
}
pub(super) async fn create(
    State(s): State<HubState>,
    headers: HeaderMap,
    Json(raw): Json<Value>,
) -> Result<(StatusCode, Json<ApiEnvelope<StoryView>>)> {
    tokio::task::spawn_blocking(move || create_sync(&s, headers, raw))
        .await
        .map_err(|_| failed())?
}
fn create_sync(
    s: &HubState,
    headers: HeaderMap,
    mut raw: Value,
) -> Result<(StatusCode, Json<ApiEnvelope<StoryView>>)> {
    fields(
        &raw,
        "project_id id epic_id release_id component_ids kind rank title summary goal done_when flag_name by stage tasks depends_on blocked_reason sort_order",
    )?;
    for field in ["title", "by"] {
        text(&raw, field)?;
    }
    if raw.get("id").is_some() {
        text(&raw, "id")?;
    }
    let digest = hash(&raw);
    let token = if headers.contains_key("idempotency-key") {
        hash(
            &one(&headers, "idempotency-key")
                .filter(|t| safe(t))
                .ok_or_else(|| bad("Invalid Idempotency-Key"))?,
        )
    } else {
        digest.clone()
    };
    if raw.get("stage").is_some_and(|v| v != "proposed") {
        return Err(bad("stage must be proposed"));
    }
    if let Some(summary) = raw.get("summary") {
        if raw.get("goal").is_some_and(|g| g != summary) {
            return Err(bad("Conflicting summary and goal"));
        }
        raw["goal"] = summary.clone();
    }
    outcome(text(&raw, "goal")?)?;
    let by = reported_by(s, text(&raw, "project_id")?, &raw)?.to_string();
    let req: CreateStoryRequest = parse(raw.clone())?;
    let pid = req.project_id.clone();
    let entry = s.find_project_entry(&pid)?;
    let _g = entry.write_lock.lock().map_err(|_| failed())?;
    let mut h = entry.inner.write().map_err(|_| failed())?;
    journal::ready(&h.project_dir)?;
    if !h
        .dataset
        .projects
        .iter()
        .any(|p| p.id == pid && p.archived_at.is_none())
    {
        return Err(bad("Use the canonical project ID"));
    }
    let id = if let Some(r) = h.workflow.iter().find(|r| r["token"] == token) {
        if r["digest"] != digest {
            return Err(status(StatusCode::CONFLICT, "Idempotency key reused"));
        }
        StoryId::new(text(r, "story")?)
    } else {
        let mut ds = h.dataset.clone();
        let base = h.log.last_seq()?;
        let ts = s.now();
        let mut patch = json!({"project_id":pid,"by":by});
        for k in ["depends_on", "sort_order", "blocked_reason"] {
            if let Some(v) = raw.get(k) {
                patch[k] = v.clone()
            }
        }
        if patch
            .get("sort_order")
            .is_some_and(|n| !matches!(n.as_i64(), Some(0..=2147483646)))
        {
            return Err(bad("Invalid sort_order"));
        }
        if !patch["blocked_reason"].is_null() {
            text(&patch, "blocked_reason")?;
        }
        if patch.get("depends_on").is_some_and(|d| !d.is_array()) {
            return Err(bad("Invalid depends_on"));
        }
        let patch: UpdateStoryRequest = parse(patch)?;
        for id in patch.depends_on.iter().flatten() {
            if !ds
                .stories
                .iter()
                .any(|x| &x.id == id && x.archived_at.is_none() && x.project_id == pid)
                || retired(&h, id.as_str()).is_some()
            {
                return Err(bad("Unknown prerequisite"));
            }
        }
        let (mut ev, id) = build_create_story(&pid, req, &mut ds, base, &ts)?;
        ev.extend(build_update_story(&pid, &id, patch, &mut ds, base + ev.len() as u64, &ts)?.0);
        if let Some(tasks) = raw.get("tasks") {
            let items = tasks
                .as_array()
                .filter(|a| a.len() <= 50)
                .ok_or_else(|| bad("Expected up to 50 tasks"))?;
            for t in items {
                fields(t, "id kind title owner done_when source_ref")?;
                let mut task = t.clone();
                task["project_id"] = json!(pid);
                task["story_id"] = json!(id);
                task["by"] = json!(by);
                ev.extend(
                    build_create_task(&pid, parse(task)?, &mut ds, base + ev.len() as u64, &ts)?.0,
                );
            }
        }
        save(
            &mut h,
            &ds,
            &ev,
            json!({"kind":"create","operator":false,"project":pid,"story":id,"by":by,"at":ts,"token":token,"digest":digest}),
        )?;
        id
    };
    let view = build_story_view(&h.dataset, &id, &probe_live(&s.live_config, s.now()).flags)
        .ok_or_else(failed)?;
    Ok((StatusCode::CREATED, Json(s.envelope(Some(pid), view))))
}
pub(super) async fn change(
    State(s): State<HubState>,
    AxumPath(id): AxumPath<String>,
    req: Request,
) -> Result<Json<Value>> {
    let (parts, body) = req.into_parts();
    if !parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next() == Some("application/json"))
    {
        return Err(bad("Expected JSON"));
    }
    let raw: Value = serde_json::from_slice(
        &axum::body::to_bytes(body, 65536)
            .await
            .map_err(|_| bad("Payload too large"))?,
    )
    .map_err(|_| bad("Invalid JSON"))?;
    tokio::task::spawn_blocking(move || {
        apply(&s, &id, &raw, parts.extensions.get(), &parts.headers)
    })
    .await
    .map_err(|_| failed())?
    .map(Json)
}
fn apply(
    s: &HubState,
    id: &str,
    v: &Value,
    peer: Option<&ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
) -> Result<Value> {
    let p = text(v, "project_id")?;
    let kind = text(v, "kind")?;
    let policy = s.policy(p);
    let extra = match kind {
        "claim" => "reviewer implementer reference",
        "delivery" => "delivery_notes test_steps",
        "pin" => "doc",
        "request" => "gate boundaries",
        "decision" => "choice",
        "revoke" | "reverse" => "",
        "outcome" => "summary",
        "retire" => "target target_revision",
        _ => return Err(bad("Unknown workflow action")),
    };
    fields(v, &format!("project_id kind by {extra}"))?;
    let operator = !matches!(kind, "claim" | "delivery" | "request");
    let by = if !operator {
        reported_by(s, p, v)?
    } else {
        &policy
            .filter(|a| browser(&a.secret, peer, headers))
            .ok_or_else(|| status(StatusCode::FORBIDDEN, "Operator access required"))?
            .owner
    };
    let pid = ProjectId::new(p);
    let entry = s.find_project_entry(&pid)?;
    let _g = entry.write_lock.lock().map_err(|_| failed())?;
    let mut h = entry.inner.write().map_err(|_| failed())?;
    journal::ready(&h.project_dir)?;
    let mut ds = h.dataset.clone();
    let x = ds
        .stories
        .iter()
        .find(|x| x.id.as_str() == id && x.project_id == pid && x.archived_at.is_none())
        .ok_or_else(|| ServerError::NotFound("Story".into()))?;
    let current = row(s, &h, x);
    if one(headers, "if-match") != Some(current["revision"].to_string().as_str()) {
        return Err(status(
            StatusCode::PRECONDITION_FAILED,
            "Story changed. Refresh and review again.",
        ));
    }
    if retired(&h, id).is_some() != (kind == "reverse") {
        return Err(bad("Check retirement state"));
    }
    if matches!(kind, "pin" | "claim" | "request" | "decision") {
        let pin = if kind == "pin" {
            &v["doc"]
        } else {
            &current["plan"]["id"]
        };
        let doc = docs(&h, x)
            .into_iter()
            .find(|d| pin == d.id.as_str())
            .ok_or_else(|| bad("Choose an active plan"))?;
        let pioneer_hub_contract::DocLocation::File { path, sha256 } = &doc.location else {
            return Err(bad("Choose a local plan"));
        };
        let base = h.project_dir.canonicalize()?;
        let file = base.join(path).canonicalize()?;
        if !file.starts_with(base)
            || !file.is_file()
            || format!("{:x}", Sha256::digest(fs::read(file)?)) != *sha256
        {
            return Err(bad("Plan changed. Refresh before continuing."));
        }
    }
    let ts = s.now();
    if !operator
        && h.workflow
            .iter()
            .rev()
            .filter(|r| {
                r["story"] == id
                    && matches!(
                        r["kind"].as_str(),
                        Some("delivery" | "claim" | "request" | "create")
                    )
                    && r["at"]
                        .as_str()
                        .is_some_and(|t| t.get(..10) == ts.get(..10))
            })
            .take(60)
            .count()
            >= 60
    {
        return Err(status(
            StatusCode::TOO_MANY_REQUESTS,
            "Daily story activity limit",
        ));
    }
    let mut r = json!({"operator":operator,"kind":kind,"project":p,"story":id,"by":by,"at":ts,"scope":current["scope"],"verified":false});
    if operator && !headers.contains_key("authorization") {
        r["attribution"]=json!("Local browser, identity unverified");
    }
    let mut events = vec![];
    match kind {
        "outcome" => {
            let summary = text(v, "summary")?;
            outcome(summary)?;
            let sid = x.id.clone();
            events = build_update_story(
                &pid,
                &sid,
                parse(json!({"project_id":p,"by":by,"summary":summary}))?,
                &mut ds,
                h.log.last_seq()?,
                &ts,
            )?
            .0;
        }
        "delivery" => {
            r["delivery_notes"] = json!(text(v, "delivery_notes")?);
            if let Some(a) = v.get("test_steps") {
                let steps = a
                    .as_array()
                    .filter(|a| {
                        a.len() <= 10
                            && a.len() % 2 == 0
                            && a.iter().all(|t| t.as_str().is_some_and(safe))
                    })
                    .ok_or_else(|| bad("Use action and expected result pairs"))?;
                r["test_steps"] = json!(steps);
            }
        }
        "pin" => {
            let doc = text(v, "doc")?;
            r["plan"] = plans(&h, x)
                .into_iter()
                .find(|d| d["id"] == doc)
                .ok_or_else(|| bad("Select an active story document"))?;
        }
        "claim" => {
            let who = text(v, "reviewer")?;
            let builder = text(v, "implementer")?;
            let roster = &policy.ok_or_else(|| bad("No roster"))?.roster;
            if current["plan"].is_null()
                || !roster.independent.iter().any(|n| n == who)
                || who.trim().to_lowercase() == builder.trim().to_lowercase()
            {
                return Err(bad("Choose an independent reviewer and current plan"));
            }
            r["reviewer"] = json!(who);
            r["implementer"] = json!(builder);
            r["reference"] = json!(text(v, "reference")?);
            r["version"] = json!(roster.version);
            r["plan"] = current["plan"].clone();
        }
        "request" => {
            let gate = text(v, "gate")?;
            if !matches!(gate, "Design" | "Test")
                || current["plan"].is_null()
                || policy.is_none()
                || x.stage.is_done()
                || (gate == "Test"
                    && (x.stage != StoryStage::OnTest
                        || !latest(&h, id, &["delivery"]).is_some_and(|n| {
                            n["test_steps"].as_array().is_some_and(|a| !a.is_empty())
                        })))
            {
                return Err(bad(
                    "Choose an active plan. Test requires On Test and trial steps.",
                ));
            }
            if !current["request"].is_null() {
                return Err(status(StatusCode::CONFLICT, "Already waiting"));
            }
            if gate == "Test" {
                r["test_steps"] =
                    latest(&h, id, &["delivery"]).ok_or_else(failed)?["test_steps"].clone();
            }
            r["gate"] = json!(gate);
            r["boundaries"] = json!(text(v, "boundaries")?);
            r["plan"] = current["plan"].clone();
        }
        "decision" => {
            let choice = text(v, "choice")?;
            if current["request"].is_null()
                || !matches!(choice, "Approve" | "Request changes" | "Hold")
            {
                return Err(bad("No matching request"));
            }
            r["request"] = current["request"]["seq"].clone();
            r["gate"] = current["request"]["gate"].clone();
            r["choice"] = json!(choice);
            r["status"] = json!("Recorded");
        }
        "revoke" => {
            let d = latest(&h, id, &["decision", "revoke"])
                .filter(|d| d["kind"] == "decision")
                .ok_or_else(|| bad("No recorded decision"))?;
            r["decision"] = d["seq"].clone();
            r["status"] = json!("Recorded");
        }
        "retire" => {
            let target = text(v, "target")?;
            let y = ds
                .stories
                .iter()
                .find(|y| y.id.as_str() == target && y.archived_at.is_none() && y.project_id == pid)
                .ok_or_else(|| bad("Unknown target"))?;
            if target == id
                || retired(&h, target).is_some()
                || row(s, &h, y)["revision"] != text(v, "target_revision")?
                || ds
                    .stories
                    .iter()
                    .any(|n| retired(&h, n.id.as_str()) == Some(id) || n.depends_on.contains(&x.id))
                || ds.tasks.iter().any(|t| {
                    t.story_id == x.id && t.archived_at.is_none() && t.stage != TaskStage::Done
                })
            {
                return Err(bad(
                    "Resolve open tasks, redirects and prerequisites before retiring",
                ));
            }
            r["target"] = json!(target);
            r["target_revision"] = v["target_revision"].clone();
        }
        "reverse" => {}
        _ => return Err(bad("Unknown action")),
    }
    save(&mut h, &ds, &events, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workflow_projection_failure_requires_restart_and_preserves_record() {
        let root = tempfile::tempdir().unwrap();
        crate::seed::seed_pioneer_0_1_0(root.path()).unwrap();
        let open = || {
            let (mut s, _) = HubState::open(root.path(), LiveProbeConfig::default()).unwrap();
            s.enable_workflow(None).unwrap();
            s
        };
        let dir = root.path().join("projects/pioneer");
        let state = open();
        let id = "story-plugins";
        let before = snapshot(&state, "pioneer").unwrap();
        let revision = before["stories"][id]["revision"].to_string();
        let mut headers = HeaderMap::new();
        headers.insert("if-match", revision.parse().unwrap());
        let send = || {
            apply(
                &state,
                id,
                &json!({"project_id":"pioneer","kind":"delivery","by":"Reporter","delivery_notes":"Recorded · Approve"}),
                None,
                &headers,
            )
        };
        FAIL_PROJECTION.set(true);
        for _ in 0..2 {
            assert!(
                send()
                    .unwrap_err()
                    .to_string()
                    .contains("restart Hub to reconcile")
            );
            assert!(journal::ready(&dir).is_err());
        }
        drop(state);
        let lock = HubState::recover_workflow(root.path(), true).unwrap();
        let (mut recovered_state, _) = HubState::open_with_lock(
            root.path(),
            lock,
            crate::projection::PROJECTION_SCHEMA_VERSION,
            LiveProbeConfig::default(),
            Arc::new(SystemClock),
        )
        .unwrap();
        recovered_state.enable_workflow(None).unwrap();
        let recovered = snapshot(&recovered_state, "pioneer").unwrap();
        let x = &recovered["stories"][id];
        assert_eq!(x["scope"], before["stories"][id]["scope"]);
        assert_eq!(x["history"].as_array().unwrap().len(), 1);
        assert_eq!(x["history"][0]["operator"], false);
        assert_eq!(x["history"][0]["kind"], "delivery");
        journal::ready(&dir).unwrap();
    }
}
