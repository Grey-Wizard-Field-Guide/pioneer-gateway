//! Recorded planning facts only. Nothing here authorizes a transition or deployment.
use super::*;
use crate::sqlite_ffi::SqliteConn;
use axum::{
    extract::{ConnectInfo, Request},
    http::HeaderMap,
};
use pioneer_hub_contract::DocTarget;
use priority::access::{browser, one, private_file};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    net::SocketAddr,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
mod actions;
pub(super) mod journal;
type Result<T> = std::result::Result<T, ServerError>;
fn bad(msg: &str) -> ServerError {
    ServerError::BadRequest(msg.into())
}
fn failed() -> ServerError {
    ServerError::Projection("Workflow unavailable".into())
}
fn status(code: StatusCode, msg: &str) -> ServerError {
    ServerError::Lifecycle(code, msg.into(), None)
}
fn hash(v: &impl Serialize) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(v).expect("JSON workflow data"))
    )
}
fn safe(s: &str) -> bool {
    !s.trim().is_empty()&&s.chars().count()<=500&&!s.chars().any(|c|c.is_control()||matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
fn key(k: &str) -> [u8; 32] {
    Sha256::digest(k.as_bytes()).into()
}
#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Roster {
    version: u64,
    independent: Vec<String>,
    supporting: Vec<String>,
    #[serde(default)]
    compatible: Vec<[String; 4]>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Private {
    project: String,
    owner: String,
    #[serde(default)]
    owner_key: String,
    roster: Roster,
    feed_key: Option<String>,
    feed_expires: Option<i64>,
    #[serde(default)]
    private: bool,
}
struct Policy {
    owner: String,
    secret: [u8; 32],
    feed: Option<([u8; 32], i64)>,
    roster: Roster,
}
#[derive(Default)]
pub(super) struct Settings {
    projects: BTreeMap<String, Policy>,
    attempts: Mutex<Vec<Instant>>,
}
impl HubState {
    pub fn recover_workflow(root: &Path, enabled: bool) -> Result<HubLockGuard> {
        journal::start(root, enabled)
    }
    pub fn enable_workflow(&mut self, path: Option<PathBuf>) -> Result<()> {
        let mut settings = Settings::default();
        if let Some(path) = path {
            let items: Vec<Private> = private_file(&path)?;
            let mut used = BTreeSet::new();
            if let Some(k) = &self.creation_key {
                used.insert(key(k));
            }
            if let Some(m) = &self.ranking {
                for a in m.values() {
                    used.insert(a.hash);
                }
            }
            for item in items {
                let r = item.roster;
                let mut names = BTreeSet::new();
                if r.version == 0
                    || !safe(&item.owner)
                    || !safe(&item.project)
                    || r.independent
                        .iter()
                        .chain(&r.supporting)
                        .any(|n| !safe(n) || !names.insert(n.trim().to_lowercase()))
                {
                    return Err(failed());
                }
                let entry = self.find_project_entry(&ProjectId::new(&item.project))?;
                let project = entry
                    .inner
                    .read()
                    .map_err(|_| failed())?
                    .dataset
                    .projects
                    .iter()
                    .find(|p| {
                        p.archived_at.is_none()
                            && (p.id.as_str() == item.project || p.slug == item.project)
                    })
                    .ok_or_else(failed)?
                    .id
                    .to_string();
                if settings.projects.contains_key(&project) {
                    return Err(failed());
                }
                for k in std::iter::once(&item.owner_key).filter(|k|!k.is_empty()).chain(item.feed_key.iter()) {
                    if k.len() < 32
                        || !k.bytes().all(|b| b.is_ascii_graphic())
                        || !used.insert(key(k))
                    {
                        return Err(failed());
                    }
                }
                let feed = item
                    .feed_key
                    .zip(item.feed_expires)
                    .filter(|_| !item.private)
                    .map(|(k, t)| (key(&k), t));
                settings.projects.insert(
                    project,
                    Policy {
                        owner: item.owner,
                        secret: key(&item.owner_key),
                        roster: r,
                        feed,
                    },
                );
            }
        }
        for entry in self.projects.read().map_err(|_| failed())?.values() {
            let mut h = entry.inner.write().map_err(|_| failed())?;
            h.workflow = journal::rebuild(
                &h.project_dir,
                h.dataset.projects.first().ok_or_else(failed)?.id.as_str(),
            )?;
        }
        self.workflow = Some(Arc::new(settings));
        Ok(())
    }
    fn policy(&self, p: &str) -> Option<&Policy> {
        self.workflow.as_ref()?.projects.get(p)
    }
}
pub(super) fn routes(api: Router<HubState>) -> Router<HubState> {
    api.route("/api/stories", post(actions::create))
        .route("/api/workflow", get(board))
        .route("/api/workflow/access", post(access))
        .route("/api/workflow/requests", get(feed))
        .route("/api/workflow/stories/{id}", post(actions::change))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    project: String,
    scope: Option<String>,
}
async fn access(State(s): State<HubState>, req: Request) -> StatusCode {
    let start = Instant::now();
    let valid = Query::<Scope>::try_from_uri(req.uri())
        .ok()
        .and_then(|q| s.policy(&q.project))
        .is_some_and(|p| browser(&p.secret, req.extensions().get(), req.headers()))
        && matches!(axum::body::to_bytes(req.into_body(),0).await,Ok(b) if b.is_empty());
    let ok = valid
        && s.workflow
            .as_ref()
            .and_then(|w| w.attempts.lock().ok())
            .is_some_and(|mut v| {
                v.retain(|t| t.elapsed() < Duration::from_secs(60));
                if v.len() >= 12 {
                    return false;
                }
                v.push(start);
                true
            });
    tokio::time::sleep_until((start + Duration::from_millis(250)).into()).await;
    if ok {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::FORBIDDEN
    }
}
fn latest<'a>(h: &'a ProjectHandle, id: &str, kinds: &[&str]) -> Option<&'a Value> {
    h.workflow
        .iter()
        .rev()
        .find(|v| v["story"] == id && kinds.contains(&v["kind"].as_str().unwrap_or("")))
}
pub(super) fn retired<'a>(h: &'a ProjectHandle, id: &str) -> Option<&'a str> {
    latest(h, id, &["retire", "reverse"])?["target"].as_str()
}
// Use one effective graph for both Cockpit and Priorities. An exception requires
// two exact reviewed story revisions in the startup roster, never stage alone.
pub(super) fn has_peers(s: &HubState, p: &str) -> bool {
    s.policy(p).is_some_and(|a| !a.roster.compatible.is_empty())
}
pub(super) fn retirements(h: &ProjectHandle) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for r in &h.workflow {
        if let Some(id) = r["story"].as_str() {
            match r["kind"].as_str() {
                Some("retire") => {
                    ids.insert(id.to_owned());
                }
                Some("reverse") => {
                    ids.remove(id);
                }
                _ => {}
            }
        }
    }
    ids
}
pub(super) fn planning(
    s: &HubState,
    data: &DataSet,
    removed: &BTreeSet<String>,
    p: &str,
) -> (DataSet, BTreeSet<String>) {
    let mut ds = DataSet {
        stories: data
            .stories
            .iter()
            .filter(|x| !removed.contains(x.id.as_str()))
            .cloned()
            .collect(),
        epics: data.epics.clone(),
        ..Default::default()
    };
    let mut peers = BTreeSet::new();
    if let Some(policy) = s.policy(p) {
        let original = &data.stories;
        for [id, rev, dep, dep_rev] in &policy.roster.compatible {
            let valid = |x: &Story, r: &str| {
                x.project_id.as_str() == p
                    && x.stage == StoryStage::OnTest
                    && x.archived_at.is_none()
                    && x.blocked_reason.is_none()
                    && hash(x) == r
            };
            if id != dep
                && !removed.contains(dep)
                && original
                    .iter()
                    .any(|x| x.id.as_str() == dep && valid(x, dep_rev))
            {
                if original.iter().any(|x| {
                    x.id.as_str() == id
                        && valid(x, rev)
                        && x.depends_on.iter().any(|d| d.as_str() == dep)
                }) {
                    let Some(x) = ds.stories.iter_mut().find(|x| x.id.as_str() == id) else {
                        continue;
                    };
                    x.depends_on.retain(|d| d.as_str() != dep);
                    peers.insert(id.clone());
                }
            }
        }
    }
    (ds, peers)
}
fn docs<'a>(h: &'a ProjectHandle, x: &Story) -> Vec<&'a Doc> {
    h.dataset
        .docs
        .iter()
        .filter(|d| {
            d.project_id == x.project_id
                && d.target == DocTarget::Story(x.id.clone())
                && d.archived_at.is_none()
        })
        .collect()
}
fn plans(h: &ProjectHandle, x: &Story) -> Vec<Value> {
    docs(h, x)
        .into_iter()
        .filter_map(|d| {
            if !d.kind.is_story_plan_or_spec() {
                return None;
            }
            let sha = review::design_hash(d, &x.project_id)?;
            Some(json!({"id":d.id,"title":d.title,"digest":sha}))
        })
        .collect()
}
fn row(s: &HubState, h: &ProjectHandle, x: &Story) -> Value {
    let id = x.id.as_str();
    let plans = plans(h, x);
    let pin = latest(h, id, &["pin"]);
    let plan = if let Some(r) = pin {
        plans.iter().find(|d| **d == r["plan"])
    } else {
        None
    };
    let tasks: Vec<_> = h
        .dataset
        .tasks
        .iter()
        .filter(|t| t.story_id == x.id && t.archived_at.is_none())
        .collect();
    let policy = s
        .policy(x.project_id.as_str())
        .map(|a| (&a.owner, &a.roster));
    let mut notes: Vec<_> = h
        .workflow
        .iter()
        .rev()
        .filter(|r| r["story"] == id)
        .take(50)
        .collect();
    notes.reverse();
    let can_revoke =
        latest(h, id, &["decision", "revoke"]).is_some_and(|r| r["kind"] == "decision");
    let last = notes.last().map(|r| &r["seq"]);
    let scope = hash(&(
        x,
        &tasks,
        &plan,
        policy,
        retired(h, id),
        latest(h, id, &["pin", "outcome", "reverse"]),
    ));
    let links: Vec<_> = h
        .dataset
        .stories
        .iter()
        .filter(|y| y.depends_on.contains(&x.id))
        .map(|y| &y.title)
        .collect();
    let open: Vec<_> = tasks
        .iter()
        .filter(|t| t.stage != TaskStage::Done)
        .map(|t| &t.title)
        .collect();
    let rev = hash(&(&scope, &plans, last, &links));
    let request = latest(h, id, &["request", "decision", "revoke"])
        .filter(|r| r["kind"] == "request" && r["scope"] == scope && plan.is_some());
    json!({"can_revoke":can_revoke,"stage":x.stage,"links":links,"open":open,"release":x.release_id,"summary":x.summary,"revision":rev,"scope":scope,"plan":plan,"plans":plans,"tasks":tasks.len(),"retired":retired(h,id),"request":request,"history":notes})
}
fn snapshot(s: &HubState, p: &str) -> Result<Value> {
    let entry = s.find_project_entry(&ProjectId::new(p))?;
    let h = entry.inner.read().map_err(|_| failed())?;
    if !h
        .dataset
        .projects
        .iter()
        .any(|x| x.id.as_str() == p && x.archived_at.is_none())
    {
        return Err(ServerError::NotFound("Project".into()));
    }
    let (ds, peers) = planning(s, &h.dataset, &retirements(&h), p);
    let graph = priority::graph::Graph::new(&ds, p, Arc::default());
    let mut stories = BTreeMap::new();
    for x in h
        .dataset
        .stories
        .iter()
        .filter(|x| x.archived_at.is_none() && x.project_id.as_str() == p)
    {
        let id = x.id.as_str();
        let mut v = row(s, &h, x);
        v["status"] = json!(if retired(&h, id).is_some() {
            "Retired"
        } else {
            match graph.label(id) {
                "Clear" if peers.contains(id) => "Also on Test",
                other => other,
            }
        });
        v["title"] = json!(x.title.chars().take(96).collect::<String>());
        stories.insert(id, v);
    }
    let components: Vec<_> = h
        .dataset
        .components
        .iter()
        .filter(|e| e.archived_at.is_none())
        .map(|e| (&e.id, &e.name))
        .collect();
    let epics: Vec<_> = ds
        .epics
        .iter()
        .filter(|e| e.archived_at.is_none())
        .map(|e| (&e.id, &e.title))
        .collect();
    let releases: Vec<_> = h
        .dataset
        .releases
        .iter()
        .filter(|r| r.archived_at.is_none())
        .map(|r| (&r.id, &r.name))
        .collect();
    Ok(
        json!({"components":components,"epics":epics,"releases":releases,"project":p,"stories":stories,"roster":s.policy(p).map(|a|&a.roster),"mode":"Recorded"}),
    )
}
async fn board(
    State(s): State<HubState>,
    Query(q): Query<Scope>,
) -> Result<Json<ApiEnvelope<Value>>> {
    let v = tokio::task::spawn_blocking(move || {
        snapshot(&s, &q.project).map(|v| s.envelope(Some(ProjectId::new(q.project)), v))
    })
    .await
    .map_err(|_| failed())??;
    Ok(Json(v))
}
async fn feed(
    State(s): State<HubState>,
    Query(q): Query<Scope>,
    req: Request,
) -> Result<Json<Value>> {
    let denied = || status(StatusCode::FORBIDDEN, "Feed unavailable");
    let (token, expiry) = s
        .policy(&q.project)
        .and_then(|p| p.feed)
        .ok_or_else(denied)?;
    if q.scope.as_deref() != Some("mine")
        || expiry <= chrono::Utc::now().timestamp()
        || expiry > chrono::Utc::now().timestamp() + 3600
        || req.headers().contains_key("origin")
        || !req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|a| a.0.ip().is_loopback())
        || !one(req.headers(), "authorization")
            .and_then(|a| a.strip_prefix("Bearer "))
            .is_some_and(|k| bool::from(token.ct_eq(&key(k))))
    {
        return Err(denied());
    }
    let v = tokio::task::spawn_blocking(move || snapshot(&s, &q.project))
        .await
        .map_err(|_| failed())??;
    let rows:Vec<_>=v["stories"].as_object().ok_or_else(failed)?.iter().filter(|(_,x)|!x["request"].is_null()).take(50).map(|(id,x)|json!({"id":id,"title":x["title"],"gate":x["request"]["gate"],"request":x["request"]["seq"]})).collect();
    Ok(Json(json!(rows)))
}

// Historical cards stay addressable. Reject legacy paths that would silently
// change a retired result or create a new dependency on a retired target.
pub(super) fn guard_retired(h: &ProjectHandle, candidate: &DataSet) -> Result<()> {
    for old in &h.dataset.stories {
        if retired(h, old.id.as_str()).is_none() {
            continue;
        }
        let tasks = |ds: &DataSet| {
            ds.tasks
                .iter()
                .filter(|t| t.story_id == old.id)
                .cloned()
                .collect::<Vec<_>>()
        };
        if !candidate.stories.contains(old)
            || tasks(candidate) != tasks(&h.dataset)
            || candidate
                .stories
                .iter()
                .any(|x| x.depends_on.contains(&old.id))
        {
            return Err(bad("Restore retired work before editing it"));
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;
    #[tokio::test]
    async fn create_compatibility_and_projection() {
        let root = tempfile::tempdir().unwrap();
        crate::seed::seed_pioneer_0_1_0(root.path()).unwrap();
        let dir = root.path().join("projects/pioneer");
        let open = || {
            HubState::open(root.path(), LiveProbeConfig::default())
                .unwrap()
                .0
        };
        let mut s = open();
        let base = json!({"project_id":"pioneer","epic_id":"epic-plugins","component_ids":["plugins"],"release_id":"0.1.0","title":"Compare changes","summary":"Compare changes before saving.","done_when":"Review changes","depends_on":["story-plugins"],"blocked_reason":"Waiting for feedback","sort_order":32,"by":"team","tasks":[{"title":"First comparison"}]});
        let post = |s: &HubState, v: Value| {
            router(s.clone()).oneshot(
                Request::post("/api/stories")
                    .header("content-type", "application/json")
                    .body(Body::from(v.to_string()))
                    .unwrap(),
            )
        };
        let mut row = base.clone();
        row["unknown"] = json!(1);
        row["id"] = json!("legacy");
        assert_eq!(post(&s, row.clone()).await.unwrap().status(), 201);
        let legacy = s
            .snapshot()
            .unwrap()
            .0
            .stories
            .into_iter()
            .find(|x| x.id.as_str() == "legacy")
            .unwrap();
        assert!(
            legacy.summary.is_empty()
                && legacy.depends_on.is_empty()
                && legacy.blocked_reason.is_none()
        );
        assert!(!dir.join("workflow.jsonl").exists());
        s.enable_workflow(None).unwrap();
        let log = EventLog::open(&dir).unwrap();
        let before = log.last_seq().unwrap();
        for (k, v) in [
            ("unknown", json!(true)),
            ("stage", json!("done")),
            ("goal", json!("Different")),
            ("tasks", json!([{"title":"ok"},{"title":"bad","oops":0}])),
            ("depends_on", json!(["unknown"])),
            ("summary", json!("hidden\u{2066}")),
        ] {
            let mut row = base.clone();
            row[k] = v;
            let response = post(&s, row).await.unwrap();
            assert_eq!(response.status(), 400, "{k}");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            if k == "unknown" {
                assert!(String::from_utf8_lossy(&body).contains("unknown"))
            }
            assert_eq!(log.last_seq().unwrap(), before);
        }
        for key in ["summary", "goal"] {
            let mut row = base.clone();
            row["id"] = json!(key);
            row.as_object_mut().unwrap().remove("summary");
            row[key] = base["summary"].clone();
            assert_eq!(post(&s, row.clone()).await.unwrap().status(), 201);
            let n = log.last_seq().unwrap();
            assert_eq!(post(&s, row).await.unwrap().status(), 201);
            assert_eq!(log.last_seq().unwrap(), n);
        }
        let snapshot_before = snapshot(&s, "pioneer").unwrap();
        drop(s);
        fs::remove_file(dir.join("index.sqlite")).unwrap();
        let mut cold = open();
        cold.enable_workflow(None).unwrap();
        assert_eq!(snapshot(&cold, "pioneer").unwrap(), snapshot_before);
        let ds = cold.snapshot().unwrap().0;
        for id in ["summary", "goal"] {
            let x = ds.stories.iter().find(|x| x.id.as_str() == id).unwrap();
            let serialized = json!(x);
            for k in [
                "summary",
                "done_when",
                "sort_order",
                "depends_on",
                "blocked_reason",
            ] {
                assert_eq!(serialized[k], base[k])
            }
            assert_eq!(ds.tasks.iter().filter(|t| t.story_id == x.id).count(), 1);
        }
    }
}
