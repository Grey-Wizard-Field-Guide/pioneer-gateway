use super::*;
use pioneer_hub_contract::{Epic, EventPayload};
type Set = BTreeSet<String>;
type Map<T> = BTreeMap<String, T>;
pub struct Graph<'a> {
    stories: Map<&'a Story>,
    epics: Map<&'a Epic>,
    unmet: Map<Set>,
    reverse: Map<Set>,
    unknown: Set,
    history: Arc<Map<Value>>,
}
fn candidate(s: &Story) -> bool {
    matches!(
        s.stage,
        StoryStage::Proposed | StoryStage::Ready | StoryStage::Approved
    )
}
fn held(s: &Story) -> bool {
    s.blocked_reason
        .as_ref()
        .is_some_and(|v| !v.trim().is_empty())
}
fn ties(v: &Value) -> (i64, i64, &str, &str) {
    (
        -v["composite_score"].as_i64().unwrap_or(-1),
        -v["rating"]["value"].as_i64().unwrap_or(0),
        v["title"].as_str().unwrap(),
        v["id"].as_str().unwrap(),
    )
}
#[derive(Default)]
pub(super) struct History {
    seq: u64,
    last: Map<(Vec<String>, Value)>,
    pub changes: Arc<Map<Value>>,
}

impl History {
    pub fn apply(&mut self, events: &[EventRecord], p: &str) -> Result<(), ServerError> {
        for e in events {
            if e.seq <= self.seq {
                continue;
            }
            if e.seq != self.seq + 1 {
                return Err(ServerError::Projection(
                    "Incomplete priority history".into(),
                ));
            }
            self.seq = e.seq;
            if let EventPayload::Node {
                id,
                kind: EntityKind::Story,
                data,
                ..
            } = &e.payload
            {
                if data["project_id"] != p {
                    continue;
                }
                let mut deps: Vec<_> = data["depends_on"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                deps.sort();
                deps.dedup();
                let pair = (deps, data["blocked_reason"].clone());
                let prev = self
                    .last
                    .insert(id.clone(), pair.clone())
                    .unwrap_or((vec![], Value::Null));
                for (field, changed) in [
                    ("depends_on", prev.0 != pair.0),
                    ("blocked_reason", prev.1 != pair.1),
                ] {
                    if changed {
                        Arc::make_mut(&mut self.changes)
                            .entry(id.clone())
                            .or_default()[field] =
                            json!({"by":e.by,"at":e.ts,"source":"as reported, unauthenticated"})
                    }
                }
            }
        }
        Ok(())
    }
}
impl<'a> Graph<'a> {
    pub fn new(ds: &'a DataSet, p: &str, history: Arc<Map<Value>>) -> Self {
        Self {
            history,
            ..Self::from_data(ds, p)
        }
    }
    fn from_data(ds: &'a DataSet, p: &str) -> Self {
        let stories: Map<_> = ds
            .stories
            .iter()
            .filter(|s| s.project_id.as_str() == p && s.archived_at.is_none())
            .map(|s| (s.id.to_string(), s))
            .collect();
        let epics = ds
            .epics
            .iter()
            .filter(|e| e.project_id.as_str() == p && e.archived_at.is_none())
            .map(|e| (e.id.to_string(), e))
            .collect();
        let mut reverse = Map::<Set>::new();
        let mut unmet = Map::<Set>::new();
        let mut unknown = Set::new();
        for (id, s) in &stories {
            let deps = unmet.entry(id.clone()).or_default();
            if s.stage.is_done() {
                continue;
            }
            for dep in &s.depends_on {
                match stories.get(dep.as_str()) {
                    None => {
                        unknown.insert(id.clone());
                    }
                    Some(t) if !t.stage.is_done() => {
                        deps.insert(dep.to_string());
                        reverse
                            .entry(dep.to_string())
                            .or_default()
                            .insert(id.clone());
                    }
                    _ => {}
                }
            }
        }
        // Peel acyclic nodes. The residual is exactly cyclic components (including
        // self-loops), missing-edge roots and all paths depending on either.
        let mut degree: Map<_> = unmet.iter().map(|(id, d)| (id.clone(), d.len())).collect();
        let mut stack: Vec<_> = degree
            .iter()
            .filter(|(id, n)| **n == 0 && !unknown.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        while let Some(id) = stack.pop() {
            for child in reverse.get(&id).into_iter().flatten() {
                let n = degree.get_mut(child).unwrap();
                *n -= 1;
                if *n == 0 && !unknown.contains(child) {
                    stack.push(child.clone())
                }
            }
        }
        unknown.extend(degree.into_iter().filter(|(_, n)| *n > 0).map(|(id, _)| id));
        Self {
            stories,
            epics,
            unmet,
            reverse,
            unknown,
            history: Arc::default(),
        }
    }
    pub fn has(&self, k: &str, id: &str) -> bool {
        match k {
            "story" => self.stories.contains_key(id),
            "epic" => self.epics.contains_key(id),
            _ => false,
        }
    }
    #[cfg(feature="hub_workflow_clarity")]
    pub fn label(&self,id:&str)->&'static str{
        if held(self.stories[id]) {"Blocked"} else if self.unknown.contains(id) {"Unknown"} else if self.clear(id) {"Clear"} else {"Blocked"}
    }
    fn clear(&self, id: &str) -> bool {
        !self.unknown.contains(id) && self.unmet[id].is_empty() && !held(self.stories[id])
    }
    fn impact(&self, roots: &Set) -> Value {
        let direct: Set = roots
            .iter()
            .flat_map(|id| self.reverse.get(id).into_iter().flatten())
            .filter(|id| !roots.contains(*id))
            .cloned()
            .collect();
        let mut seen = direct.clone();
        let mut stack: Vec<_> = direct.iter().cloned().collect();
        while let Some(x) = stack.pop() {
            for y in self.reverse.get(&x).into_iter().flatten() {
                if !roots.contains(y) && seen.insert(y.clone()) {
                    stack.push(y.clone())
                }
            }
        }
        let epics = |ids: &Set| {
            ids.iter()
                .map(|i| self.stories[i].epic_id.to_string())
                .filter(|k| self.epics.contains_key(k))
                .collect::<Set>()
        };
        let freed: Set = direct
            .iter()
            .filter(|id| {
                candidate(self.stories[*id])
                    && !held(self.stories[*id])
                    && self.unmet[*id].is_subset(roots)
                    && !self.unknown.contains(*id)
            })
            .cloned()
            .collect();
        let immediate = epics(&direct);
        json!({"freed":freed,"direct":direct,"indirect":seen.difference(&direct).collect::<Vec<_>>(),"direct_epics":immediate,"indirect_epics":epics(&seen).difference(&immediate).collect::<Vec<_>>()})
    }
    pub(super) fn view(
        &self,
        q: &Filter,
        ratings: &Ratings,
        goals: &Goals,
        rev: &str,
        path: Option<&(String, String)>,
    ) -> Result<Value, StatusCode> {
        let kind = path
            .map(|t| t.0.as_str())
            .or(q.kind.as_deref())
            .unwrap_or("story");
        let mut rows = vec![];
        let mut unscored = 0;
        let make = |k: &str, id: &str, title: &str, ready: &str, roots: Set| {
            let e = ratings.get(&(k.to_owned(), id.to_owned()));
            let rating = e
                .and_then(|e| e.rating.as_ref())
                .filter(|r| goals.contains_key(&r.goal_id));
            let impact = if ready == "unknown" {
                Value::Null
            } else {
                self.impact(&roots)
            };
            let count = impact["freed"].as_array().map(Vec::len);
            let score = rating
                .filter(|_| matches!(ready, "clear" | "waiting"))
                .map(|r| 4 * r.value + 2 * r.ease + 3 * count.unwrap_or(0).min(3) as u8);
            json!({"kind":k,"id":id,"title":title,"rating":rating,"rating_etag":tag(&q.project,k,id,ratings,rev),"score_source":if rating.is_some(){"explicit"}else{"unscored"},"readiness":ready,"impact":impact,"unlocks_count":count,"composite_score":score,"rank":null,"lead_story_id":null,"retired_goal":rating.is_none()&&e.is_some_and(|e|e.rating.is_some())})
        };
        let mut groups = Map::<Vec<Value>>::new();
        for (id, s) in &self.stories {
            let in_scope = (!q.open_only || q.active.contains(s.release_id.as_str())) && q
                .release
                .as_deref()
                .is_none_or(|r| r == s.release_id.as_str());
            let is_candidate = candidate(s);
            let ready = if s.stage.is_done() {
                "done"
            } else if self.unknown.contains(id) {
                "unknown"
            } else if !self.clear(id) {
                "waiting"
            } else if !is_candidate {
                "active"
            } else {
                "clear"
            };
            let mut row = make(
                "story",
                id,
                &s.title,
                ready,
                if ready == "clear" {
                    Set::from([id.clone()])
                } else {
                    Set::new()
                },
            );
            row["release_id"]=json!(s.release_id);
            row["stage"] = json!(s.stage);
            row["hold"] = json!(s.blocked_reason);
            row["blocked_by_count"] = if ready == "unknown" {
                Value::Null
            } else {
                json!(self.unmet[id].len())
            };
            row["prerequisites"] = json!(self.unmet[id]);
            row["history"] = json!(self.history.get(id));
            let epic = s.epic_id.as_str();
            if let Some(e) = self.epics.get(epic) {
                row["epic_id"] = json!(epic);
                row["epic"] = json!(e.title)
            }
            if !is_candidate || !in_scope {
                if kind == "story" && path.is_some_and(|t| t.1 == *id) {
                    row["composite_score"] = Value::Null;
                    return Ok(row);
                }
                if kind == "story" && in_scope && s.stage.is_done() && q.include_done {
                    rows.push(row)
                }
                continue;
            }
            if row["rating"].is_null() && q.epic.as_deref().is_none_or(|x| x == epic) {
                unscored += 1
            }
            if kind == "story" {
                rows.push(row)
            } else {
                groups.entry(epic.into()).or_default().push(row)
            }
        }
        if kind == "epic" {
            for (id, e) in &self.epics {
                let mut children = groups.remove(id).unwrap_or_default();
                if children.is_empty() && !path.is_some_and(|t| t.1 == *id) {
                    continue;
                }
                children.sort_by(|a, b| ties(a).cmp(&ties(b)));
                let roots: Set = children
                    .iter()
                    .filter(|v| v["readiness"] == "clear")
                    .map(|v| v["id"].as_str().unwrap().to_owned())
                    .collect();
                let ready = if !roots.is_empty() {
                    "clear"
                } else if children.is_empty() {
                    "inactive"
                } else if children.iter().any(|v| v["readiness"] == "unknown") {
                    "unknown"
                } else {
                    "waiting"
                };
                let mut row = make("epic", id, &e.title, ready, roots);
                row["combined"] = row["impact"].clone();
                row["blocked_by_count"] =
                    if children.iter().any(|v| v["blocked_by_count"].is_null()) {
                        Value::Null
                    } else {
                        json!(
                            children
                                .iter()
                                .flat_map(|c| c["prerequisites"].as_array().unwrap())
                                .filter_map(Value::as_str)
                                .collect::<SetRef>()
                                .len()
                        )
                    };
                row["hold"] = json!(
                    children
                        .iter()
                        .any(|v| v["hold"].as_str().is_some_and(|s| !s.trim().is_empty()))
                );
                if row["rating"].is_null()
                    && let Some(lead) = children
                        .iter()
                        .find(|v| v["readiness"] == "clear" && !v["rating"].is_null())
                {
                    for key in ["rating", "composite_score", "impact", "unlocks_count"] {
                        row[key] = lead[key].clone()
                    }
                    row["score_source"] = json!("lead");
                    row["lead_story_id"] = lead["id"].clone();
                }
                row["children"] = json!(children);
                rows.push(row)
            }
        } else if kind != "story" {
            return Err(BAD);
        }
        let key = |r: &Value| {
            let t = if r["score_source"] == "lead" {
                r["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["id"] == r["lead_story_id"])
                    .unwrap()
            } else {
                r
            };
            let (a, b, c, d) = ties(t);
            (a, b, c.to_owned(), d.to_owned())
        };
        rows.sort_by_cached_key(key);
        let mut rank = 0;
        for row in &mut rows {
            if row["readiness"] == "clear" && !row["composite_score"].is_null() {
                rank += 1;
                row["rank"] = json!(rank)
            }
        }
        if let Some((_, id)) = path {
            return rows.into_iter().find(|v| v["id"] == *id).ok_or(MISS);
        }
        rows.retain(|v| {
            q.epic
                .as_ref()
                .is_none_or(|e| v[if kind == "epic" { "id" } else { "epic_id" }] == *e)
                && (!q.unblocked_only || v["readiness"] == "clear")
        });
        let waiting = |v: &Value| matches!(v["readiness"].as_str(), Some("waiting" | "unknown"));
        let counts = json!({"ranked":rows.iter().filter(|v|!v["rank"].is_null()).count(),"unscored":unscored,"waiting":rows.iter().filter(|v|waiting(v)).count()});
        match q.tab.as_deref() {
            None => {}
            Some("ranked") => {
                rows.retain(|v| !v["rank"].is_null() || kind == "epic" || v["readiness"] == "done")
            }
            Some("waiting") => rows.retain(waiting),
            Some("unscored") => rows.retain_mut(|v| {
                if let Some(c) = v["children"].as_array_mut() {
                    c.retain(|r| r["rating"].is_null());
                    !c.is_empty()
                } else {
                    v["rating"].is_null() && v["readiness"] != "done"
                }
            }),
            _ => return Err(BAD),
        }
        Ok(json!({"rows":rows,"counts":counts}))
    }
}
type SetRef<'a> = BTreeSet<&'a str>;

#[cfg(test)]
mod tests {
    use super::*;
    fn dataset() -> DataSet {
        let mut ds = crate::seed::build_pioneer_0_1_0_dataset();
        let mut template = ds.stories[0].clone();
        template.stage = StoryStage::Approved;
        template.blocked_reason = None;
        ds.stories.clear();
        for (id, parents) in [
            ("a", ""),
            ("b", "a"),
            ("c", "a"),
            ("d", "bc"),
            ("e", "a"),
            ("f", "h"),
            ("g", "f"),
            ("h", "f"),
            ("i", "i"),
            ("j", "z"),
            ("k", "j"),
            ("m", "x"),
            ("n", "y"),
            ("x", ""),
            ("y", ""),
        ] {
            let mut s = template.clone();
            s.id = StoryId::new(id);
            s.release_id = ReleaseId::new(if id == "a" { "first" } else { "later" });
            s.depends_on = parents
                .chars()
                .map(|c| StoryId::new(c.to_string()))
                .collect();
            if id == "e" {
                s.blocked_reason = Some("hold".into())
            }
            if id == "x" {
                s.archived_at = Some("date".into())
            }
            if id == "y" {
                s.project_id = ProjectId::new("foreign")
            }
            ds.stories.push(s);
        }
        ds
    }
    #[test]
    fn cycles_missing_archived_and_foreign_paths_do_not_disclose_or_rank() {
        let ds = dataset();
        let g = Graph::from_data(&ds, "pioneer");
        assert_eq!(g.unknown.len(), 8);
        let data = g
            .view(&Filter::default(), &Ratings::new(), &Goals::new(), "", None)
            .unwrap();
        for r in data["rows"].as_array().unwrap() {
            if g.unknown.contains(r["id"].as_str().unwrap()) {
                for f in [
                    "blocked_by_count",
                    "unlocks_count",
                    "rank",
                    "composite_score",
                ] {
                    assert!(r[f].is_null())
                }
            }
            assert!(!matches!(r["id"].as_str(), Some("x" | "y")));
            assert!(
                !r["prerequisites"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v == "x" || v == "y" || v == "z")
            )
        }
    }
    #[test]
    fn diamond_and_hold_across_releases() {
        let ds = dataset();
        let g = Graph::from_data(&ds, "pioneer");
        let v = g.impact(&Set::from(["a".into()]));
        assert_eq!(v["freed"], json!(["b", "c"]));
        assert_eq!(v["indirect"], json!(["d"]));
        let v = g.impact(&Set::from(["b".into(), "c".into()]));
        assert_eq!(v["freed"], json!(["d"]));
    }
    #[test]
    fn epic_override_waits_without_a_clear_child() {
        let ds = dataset();
        let g = Graph::from_data(&ds, "pioneer");
        let id = ds.stories[0].epic_id.to_string();
        let mut ratings = Ratings::new();
        for (kind, key) in [("story", "a"), ("epic", &id)] {
            ratings.insert(
                (kind.into(), key.into()),
                Event {
                    seq: 1,
                    project_id: "pioneer".into(),
                    kind: kind.into(),
                    id: key.into(),
                    rating: Some(Rating {
                        goal_id: "g".into(),
                        value: 3,
                        ease: 2,
                        rationale: String::new(),
                    }),
                    clear: false,
                    ts: String::new(),
                    by: "operator".into(),
                    goal_list_revision: String::new(),
                },
            );
        }
        let q = |release: &str, ratings: &Ratings| {
            g.view(
                &Filter {
                    release: Some(release.into()),
                    kind: Some("epic".into()),
                    ..Default::default()
                },
                ratings,
                &Goals::from([("g".into(), "Goal".into())]),
                "rev",
                None,
            )
            .unwrap()["rows"][0]
                .clone()
        };
        let filtered=g.view(&Filter{open_only:true,active:["first".to_owned()].into(),..Default::default()},
            &ratings,&Goals::from([("g".into(),"Goal".into())]),"rev",None).unwrap();
        let rows=filtered["rows"].as_array().unwrap();
        assert!(!rows.is_empty() && rows.iter().all(|r|r["release_id"]=="first"));
        assert_eq!(q("first", &ratings)["composite_score"], 22);
        assert!(q("later", &ratings)["rank"].is_null());
        ratings.remove(&("epic".into(), id));
        assert_eq!(q("first", &ratings)["lead_story_id"], "a");
    }
}
