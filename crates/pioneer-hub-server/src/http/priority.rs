use super::*;
use axum::{
    extract::{ConnectInfo, Request},
    http::HeaderMap,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, net::SocketAddr};
pub(super) mod access;
mod cache;
pub(super) use cache::Cache;
pub(super) mod graph;
mod store;
type Goals = BTreeMap<String, String>;
pub(super) type Config = BTreeMap<String, access::ProjectAccess>;
type Ratings = BTreeMap<(String, String), Event>;
fn hash(v: impl Serialize) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&v).expect("serializable rating"))
    )
}
fn line(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count()<=160 && !s.chars().any(|c|c.is_control()||matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Rating {
    goal_id: String,
    value: u8,
    ease: u8,
    #[serde(default)]
    rationale: String,
}
impl Rating {
    fn valid(&self) -> bool {
        (1..=5).contains(&self.value)
            && (1..=5).contains(&self.ease)
            && line(&self.goal_id)
            && (self.rationale.is_empty() || line(&self.rationale))
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Event {
    seq: usize,
    project_id: String,
    kind: String,
    id: String,
    rating: Option<Rating>,
    clear: bool,
    goal_list_revision: String,
    by: String,
    ts: String,
}
fn tag(p: &str, k: &str, id: &str, ratings: &Ratings, rev: &str) -> String {
    format!(
        "\"{}\"",
        hash((p, k, id, ratings.get(&(k.into(), id.into())), rev))
    )
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    project: String,
    kind: Option<String>,
    release: Option<String>,
    #[serde(default)]
    open_only: bool,
    #[serde(skip)]
    active: BTreeSet<String>,
    epic: Option<String>,
    tab: Option<String>,
    #[serde(default)]
    unblocked_only: bool,
    #[serde(default)]
    include_done: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    project_id: String,
    by: String,
    goal_id: String,
    value: u8,
    ease: u8,
    #[serde(default)]
    rationale: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clear {
    project_id: String,
    by: String,
    clear: bool,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Patch {
    Set(Edit),
    Remove(Clear),
}
const DENY: StatusCode = StatusCode::FORBIDDEN;
const BAD: StatusCode = StatusCode::BAD_REQUEST;
const DOWN: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const MISS: StatusCode = StatusCode::NOT_FOUND;
pub fn routes(router: Router<HubState>) -> Router<HubState> {
    router
        .route("/api/priorities", get(list))
        .route("/api/priorities/access", post(probe))
        .route("/api/priorities/{kind}/{id}", get(detail).patch(update))
}
async fn probe(State(state): State<HubState>, req: Request) -> StatusCode {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Scope {
        project: String,
    }
    let Ok(Query(q)) = Query::<Scope>::try_from_uri(req.uri()) else {
        return DENY;
    };
    if !access::allowed(&state, &q.project, req.extensions().get(), req.headers())
        || !matches!(axum::body::to_bytes(req.into_body(),0).await,Ok(b) if b.is_empty())
    {
        return DENY;
    }
    StatusCode::NO_CONTENT
}
type Reply = Result<Response, StatusCode>;
async fn list(State(s): State<HubState>, Query(q): Query<Filter>) -> Reply {
    dispatch(s, q, None, None).await
}
async fn detail(
    State(s): State<HubState>,
    AxumPath(path): AxumPath<(String, String)>,
    Query(q): Query<Filter>,
) -> Reply {
    dispatch(s, q, Some(path), None).await
}
struct Write {
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    rating: Option<Rating>,
    by: String,
}
async fn update(
    State(s): State<HubState>,
    AxumPath(path): AxumPath<(String, String)>,
    req: Request,
) -> Reply {
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().copied();
    let bytes = axum::body::to_bytes(body, 8192).await.map_err(|_| BAD)?;
    let (project, by, rating) = match serde_json::from_slice(&bytes).map_err(|_| BAD)? {
        Patch::Set(e) => (
            e.project_id,
            e.by,
            Some(Rating {
                goal_id: e.goal_id,
                value: e.value,
                ease: e.ease,
                rationale: e.rationale,
            }),
        ),
        Patch::Remove(c) if c.clear => (c.project_id, c.by, None),
        _ => return Err(BAD),
    };
    if !access::allowed(&s, &project, peer.as_ref(), &headers) {
        return Err(DENY);
    }
    if !access::one(&headers, "content-type")
        .is_some_and(|t| t.split(';').next() == Some("application/json"))
    {
        return Err(BAD);
    }
    dispatch(
        s,
        Filter {
            project,
            ..Default::default()
        },
        Some(path),
        Some(Write {
            headers,
            peer,
            rating,
            by,
        }),
    )
    .await
}
async fn dispatch(
    s: HubState,
    q: Filter,
    path: Option<(String, String)>,
    write: Option<Write>,
) -> Reply {
    // Keep graph work and filesystem calls off the asynchronous server pool.
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = if write.is_none() {
        Some(READS.try_acquire().map_err(|_| DOWN)?)
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        run(&s, q, path, write)
    })
    .await
    .map_err(|_| DOWN)?
}
fn run(s: &HubState, mut q: Filter, path: Option<(String, String)>, write: Option<Write>) -> Reply {
    let p = &q.project;
    let entry = s.find_project_entry(&ProjectId::new(p)).map_err(|_| MISS)?;
    let guard = if write.is_some() {
        Some(entry.write_lock.lock().map_err(|_| DOWN)?)
    } else {
        None
    };
    let h = entry.inner.read().map_err(|_| DOWN)?;
    if !h
        .dataset
        .projects
        .iter()
        .any(|x| x.id.as_str() == p && x.archived_at.is_none())
    {
        return Err(MISS);
    }
    let goals = s
        .ranking
        .as_ref()
        .and_then(|m| m.get(p))
        .map(|x| x.goals.clone())
        .unwrap_or_default();
    let rev = hash(&goals);
    let mut releases:Vec<_>=h.dataset.releases.iter()
        .filter(|r|r.project_id.as_str()==p && r.archived_at.is_none())
        .map(|r|(r.sort_order,r.id.to_string(),r.name.clone())).collect();
    releases.sort();
    q.active=releases.iter().map(|(_,id,_)|id.clone()).collect();
    let cache = h.current_ratings()?;
    let seq = cache.seq;
    let mut ratings = cache.ratings.clone();
    let data = cache.data.clone();
    #[cfg(feature="hub_workflow_clarity")]
    let retired = s.workflow.as_ref().map(|_|workflow::retirements(&h));
    let history = cache.history.changes.clone();
    drop(h);
    #[cfg(feature="hub_workflow_clarity")]
    let data = match retired {
        Some(ids) if !ids.is_empty() || workflow::has_peers(s,p) =>
            Arc::new(workflow::planning(s,&data,&ids,p).0),
        _=>data,
    };
    let graph = graph::Graph::new(&data, p, history);
    if let Some((k, id)) = &path {
        if !graph.has(k, id) {
            return Err(MISS);
        }
        if let Some(w) = write {
            if !access::allowed(s, p, w.peer.as_ref(), &w.headers) {
                return Err(DENY);
            }
            if !line(&w.by)
                || w.rating
                    .as_ref()
                    .is_some_and(|r| !r.valid() || !goals.contains_key(&r.goal_id))
            {
                return Err(BAD);
            }
            if !w.headers.contains_key("if-match") {
                return Err(StatusCode::PRECONDITION_REQUIRED);
            }
            let t = access::one(&w.headers, "if-match").ok_or(BAD)?;
            if t.len() != 66
                || !t.starts_with('"')
                || !t.ends_with('"')
                || !t.as_bytes()[1..65].iter().all(u8::is_ascii_hexdigit)
            {
                return Err(BAD);
            }
            if t != tag(p, k, id, &ratings, &rev) {
                return Err(StatusCode::PRECONDITION_FAILED);
            }
            let e = Event {
                seq: seq + 1,
                project_id: p.clone(),
                kind: k.clone(),
                id: id.clone(),
                clear: w.rating.is_none(),
                rating: w.rating,
                by: w.by,
                ts: s.now().to_string(),
                goal_list_revision: rev.clone(),
            };
            let mut handle = entry.inner.write().map_err(|_| DOWN)?;
            handle.current_ratings()?;
            ratings = handle.save_rating(e)?;
        }
    }
    drop(guard);
    let mut data = graph.view(&q, &ratings, &goals, &rev, path.as_ref())?;
    let mut headers = HeaderMap::new();
    if let Some((k, id)) = path {
        let etag = tag(p, &k, &id, &ratings, &rev);
        headers.insert(header::ETAG, etag.parse().map_err(|_| DOWN)?);
    } else {
        data["open_releases"]=json!(releases.iter().map(|(_,id,name)|(id,name)).collect::<Vec<_>>());
        data["snapshot_revision"] = json!(hash((&data, &rev)));
        data["goals"] = json!(goals);
        data["goal_list_revision"] = json!(rev);
    }
    Ok((headers, Json(s.envelope(Some(ProjectId::new(p)), data))).into_response())
}

#[test]
fn five_point_scale(){
    for v in 0..=6 {for e in 0..=6 {
        let rating=Rating{goal_id:"g".into(),value:v,ease:e,rationale:String::new()};
        assert_eq!(rating.valid(),v>0 && v<6 && e>0 && e<6);
    }}
}
