//! Pure-Rust navigator data types and helpers shared across the 2D Map Debugger views.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Summary {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub folders: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Project {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub repos: Vec<Repo>,
    #[serde(default)]
    pub store: Option<StoreReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Repo {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub rust: bool,
    #[serde(default)]
    pub maps: Vec<String>,
    #[serde(default)]
    pub job: Option<Job>,
    #[serde(default)]
    pub commits: u64,
    #[serde(default)]
    pub desks: DeskCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct DeskCounts {
    #[serde(default)]
    pub working: u64,
    #[serde(default)]
    pub waiting: u64,
    #[serde(default)]
    pub blocked: u64,
    #[serde(default)]
    pub idle: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub short: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub files: Vec<Changed>,
    #[serde(default)]
    pub maps: Vec<String>,
    #[serde(default)]
    pub job: Option<Job>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Changed {
    pub path: String,
    pub change: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Job {
    pub state: String,
    pub step: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub log: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct StoreReport {
    #[serde(default)]
    pub nodes: u64,
    #[serde(default)]
    pub edges: u64,
    #[serde(default)]
    pub assets: u64,
    #[serde(rename = "buffer instances", default)]
    pub buffer: u64,
    #[serde(rename = "home rows", default)]
    pub home: BTreeMap<String, u64>,
    #[serde(rename = "not ready for flush", default)]
    pub not_ready: u64,
    #[serde(default)]
    pub embedded: u64,
    #[serde(rename = "destroyed (kept as history)", default)]
    pub destroyed: u64,
    #[serde(rename = "rule breaks", default)]
    pub breaks: u64,
    #[serde(rename = "rule breaks (first 20)", default)]
    pub first_breaks: Vec<String>,
    #[serde(default)]
    pub doors: Vec<Door>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Door {
    pub door: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub made: String,
    #[serde(default)]
    pub what: String,
    #[serde(default)]
    pub crossings: Vec<DoorCrossing>,
    #[serde(rename = "declared by", default)]
    pub declared_by: Vec<String>,
    #[serde(rename = "crossed by", default)]
    pub crossed_by: Vec<Crossing>,
    #[serde(default)]
    pub finding: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DoorCrossing {
    pub who: String,
    pub does: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Crossing {
    pub system: String,
    pub relation: String,
    pub onto: String,
    #[serde(default)]
    pub when: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Hit {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub alike: u64,
    #[serde(default)]
    pub map: Option<String>,
    #[serde(default)]
    pub map_node: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Found {
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub searched: u64,
    #[serde(default)]
    pub results: Vec<Hit>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Viewpoint {
    FloorPlan,
    SystemView,
    EntityView,
    Grid,
    History,
}

impl Viewpoint {
    pub const ALL: [Viewpoint; 5] = [
        Viewpoint::FloorPlan,
        Viewpoint::SystemView,
        Viewpoint::EntityView,
        Viewpoint::Grid,
        Viewpoint::History,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Viewpoint::FloorPlan => "Floor plan",
            Viewpoint::SystemView => "System view",
            Viewpoint::EntityView => "Entity view",
            Viewpoint::Grid => "Grid",
            Viewpoint::History => "History",
        }
    }

    pub fn stem(self) -> Option<&'static str> {
        match self {
            Viewpoint::SystemView => Some("systemview"),
            Viewpoint::EntityView => Some("entities"),
            Viewpoint::Grid => Some("grid"),
            Viewpoint::FloorPlan | Viewpoint::History => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Viewpoint::FloorPlan => "floor-plan",
            Viewpoint::SystemView => "system-view",
            Viewpoint::EntityView => "entity-view",
            Viewpoint::Grid => "grid",
            Viewpoint::History => "history",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct DeskLight {
    pub name: String,
    pub nodes: Vec<String>,
    pub columns: Vec<u32>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct DeskFilter {
    pub piece: String,
    pub name: String,
    pub systemview: Vec<String>,
    pub entities: Vec<String>,
    pub grid: Vec<u32>,
    pub commits: Vec<String>,
}

impl DeskFilter {
    pub fn light(&self, vp: Viewpoint) -> Option<DeskLight> {
        let (nodes, columns) = match vp {
            Viewpoint::SystemView => (self.systemview.clone(), Vec::new()),
            Viewpoint::EntityView => (self.entities.clone(), Vec::new()),
            Viewpoint::Grid => (Vec::new(), self.grid.clone()),
            Viewpoint::FloorPlan | Viewpoint::History => return None,
        };
        Some(DeskLight {
            name: self.name.clone(),
            nodes,
            columns,
        })
    }
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct ViewPlace {
    pub selected: Option<String>,
    pub viewport: Option<(f64, f64, f64)>,
    pub reveal: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct About {
    pub title: String,
    pub note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dot {
    Idle,
    Working,
    Waiting,
    Blocked,
}

impl Dot {
    pub fn class(self) -> &'static str {
        match self {
            Dot::Idle => "mdb-dot mdb-dot-idle",
            Dot::Working => "mdb-dot mdb-dot-working",
            Dot::Waiting => "mdb-dot mdb-dot-waiting",
            Dot::Blocked => "mdb-dot mdb-dot-blocked",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Dot::Idle => "idle: every desk is idle",
            Dot::Working => "working: a desk is being read (a generate, or maps being made at a commit)",
            Dot::Waiting => "waiting: a desk has a finding that waits for you",
            Dot::Blocked => "blocked: the last generate of a repo failed",
        }
    }
}

pub fn dot(p: &Project) -> Dot {
    let any = |f: fn(&DeskCounts) -> u64| p.repos.iter().any(|r| f(&r.desks) > 0);
    if any(|d| d.blocked) {
        return Dot::Blocked;
    }
    if any(|d| d.waiting) {
        return Dot::Waiting;
    }
    let no_desks = |r: &Repo| {
        let d = r.desks;
        d.working + d.waiting + d.blocked + d.idle == 0
    };
    let running_bare = p
        .repos
        .iter()
        .any(|r| no_desks(r) && r.job.as_ref().is_some_and(|j| j.state == "running"));
    if any(|d| d.working) || running_bare {
        return Dot::Working;
    }
    Dot::Idle
}

/// The map's path under `/maps/` for a map viewpoint, at the head or at a commit.
pub fn map_path(slug: &str, repo: &str, commit: Option<&str>, vp: Viewpoint) -> Option<String> {
    let stem = vp.stem()?;
    Some(match commit {
        Some(sha) => format!("projects/{slug}/{repo}/at/{sha}/{stem}.json"),
        None => format!("projects/{slug}/{repo}/{stem}.json"),
    })
}

/// The commits that have generated maps, in history order.
pub fn made(commits: &[Commit]) -> Vec<&Commit> {
    commits.iter().filter(|c| !c.maps.is_empty()).collect()
}

/// Map a search hit's `view` string to its [`Viewpoint`].
pub fn viewpoint_of(hit_view: &str) -> Option<Viewpoint> {
    match hit_view {
        "system view" => Some(Viewpoint::SystemView),
        "entity view" => Some(Viewpoint::EntityView),
        "grid" => Some(Viewpoint::Grid),
        _ => None,
    }
}

/// Filter commits to those matching an optional desk filter.
pub fn kept_commits(list: &[Commit], desk: Option<&DeskFilter>) -> Vec<Commit> {
    match desk {
        None => list.to_vec(),
        Some(d) => list
            .iter()
            .filter(|c| d.commits.iter().any(|k| k == &c.sha))
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_priority_and_map_paths() {
        let r = Repo {
            desks: DeskCounts {
                working: 1,
                waiting: 2,
                blocked: 0,
                idle: 3,
            },
            ..Default::default()
        };
        assert_eq!(
            dot(&Project {
                repos: vec![r],
                ..Default::default()
            }),
            Dot::Waiting
        );
        assert_eq!(
            map_path("p", "r", None, Viewpoint::SystemView).as_deref(),
            Some("projects/p/r/systemview.json")
        );
        assert_eq!(
            map_path("p", "r", Some("aaaa"), Viewpoint::Grid).as_deref(),
            Some("projects/p/r/at/aaaa/grid.json")
        );
        assert_eq!(viewpoint_of("entity view"), Some(Viewpoint::EntityView));
    }
}
