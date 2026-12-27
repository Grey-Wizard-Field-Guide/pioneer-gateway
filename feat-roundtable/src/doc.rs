//! The round-table document: exactly what the spike service answers (part 5 of the spike file).
//! Places are metres in the room: x east, z south, from the room's north-west corner; yaw is
//! degrees clockwise from north, the way a desk faces.

use serde::Deserialize;

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct FloorPlan {
    pub project: String,
    pub repo: String,
    pub commit: String,
    pub head: bool,
    pub room: RoomSize,
    pub table: TableRow,
    pub programs: Vec<ProgramRow>,
    pub desks: Vec<DeskRow>,
    /// How the desks work together: one link per thing two desks share, and one per request a desk
    /// makes of another program. A request is drawn on the table; a thing shared is drawn as its
    /// blocks' connections through its door, and as a link only when no connection crosses it.
    #[serde(default)]
    pub links: Vec<LinkRow>,
    /// The addresses other programs answer at, as the links between programs name them.
    #[serde(default)]
    pub elsewhere: Vec<ElsewhereRow>,
    /// The blocks: each desk's top-level group boxes of the System view (then of the Entity view),
    /// named as the view names them, each at its place in front of its desk.
    pub blocks: Vec<BlockRow>,
    /// The resources, from the block holding the code that reaches for one to the block holding
    /// the method it goes through (or to the resource's desk).
    pub connections: Vec<ConnectionRow>,
    /// The faint lines: a block whose system spawns or writes an entity of another block.
    #[serde(default)]
    pub ties: Vec<TieRow>,
    pub doors: Vec<DoorRow>,
    pub walls: Vec<WallRow>,
    pub entrance: Option<EntranceRow>,
    pub run: Option<RunRow>,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct RoomSize {
    pub width: f32,
    pub depth: f32,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct ProgramRow {
    pub name: String,
    pub started_by: String,
    pub runs: String,
    pub old: bool,
    pub from: f32,
    pub to: f32,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct TableRow {
    pub x: f32,
    pub z: f32,
    pub rx: f32,
    pub rz: f32,
    /// What the table's middle keeps free for how the programs run and the run button, in metres;
    /// no block is laid there and no line is drawn through it.
    #[serde(default)]
    pub middle: Option<MiddleRow>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct MiddleRow {
    pub width: f32,
    pub depth: f32,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct DeskRow {
    pub piece: String,
    pub name: String,
    /// What it is for, in one line, from the crate's own words ("no description in the code").
    #[serde(default)]
    pub description: String,
    pub x: f32,
    pub z: f32,
    pub yaw: f32,
    pub by_hand: bool,
    pub state: DeskState,
    pub intents: u32,
    pub broken: Option<String>,
    pub program: String,
    pub folder: String,
    pub why: Vec<String>,
    pub lights: Lights,
    pub commits: Vec<String>,
}

/// A link: a door between desks (from the desk that makes it to a desk that crosses it), or a
/// request a desk makes of another program (from the asking desk to `elsewhere:<address>`).
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct LinkRow {
    pub level: String,
    pub name: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub stream: bool,
    pub words: String,
    pub made: String,
    pub parts: Vec<String>,
}

impl LinkRow {
    pub fn between_programs(&self) -> bool {
        self.to.starts_with("elsewhere:")
    }
}

/// An address another program answers at; `answered_by` is its section when the maps say who.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct ElsewhereRow {
    pub name: String,
    pub address: String,
    pub answered_by: Option<String>,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Lights {
    pub systemview: Vec<String>,
    pub entities: Vec<String>,
    pub grid: Vec<u32>,
}

/// A block: one top-level group box of a view for the desk in front of it (or one item of the
/// desk's in no box). `items` are the box's own items of that desk, `inner` the boxes of the same
/// desk below it, each with its items; `count` is all of them.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct BlockRow {
    pub piece: String,
    pub name: String,
    pub count: u32,
    pub items: Vec<ItemRow>,
    #[serde(default)]
    pub inner: Vec<InnerRow>,
    pub full: String,
    pub kind: BlockKind,
    /// The view the box is from: "systemview" or "entities".
    pub view: String,
    pub near: Vec<String>,
    /// The middle of its mark.
    pub x: f32,
    pub z: f32,
    /// The side of its mark its words are written on: "east" (the usual), or "west" for a block in
    /// front of a desk on the table's east side, so its mark faces the desk.
    #[serde(default = "east")]
    pub side: String,
    pub intents: u32,
}

fn east() -> String {
    "east".to_string()
}

impl BlockRow {
    /// Its words are written west of its mark.
    pub fn words_west(&self) -> bool {
        self.side == "west"
    }
}

/// An item of a block: its store id and its name as the view writes it.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct ItemRow {
    pub piece: String,
    pub name: String,
}

/// A box below a block's own (the same desk's), by its name in the view, with its items.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct InnerRow {
    pub name: String,
    pub items: Vec<ItemRow>,
}

/// A faint line: a system (`from`) that spawns or writes an entity (`to`).
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct TieRow {
    pub from: String,
    pub to: String,
    pub does: String,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct ConnectionRow {
    pub resource: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub door: Option<String>,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct DoorRow {
    pub name: String,
    pub declared_by: String,
    pub onto: String,
    pub crossings: u32,
    pub x: f32,
    pub z: f32,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct WallRow {
    pub name: String,
    pub kind: WallKind,
    pub wall: Side,
    pub beside: String,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct EntranceRow {
    pub name: String,
    pub wall: Side,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct RunRow {
    pub label: String,
    pub address: String,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum DeskState {
    Idle,
    Working,
    Waiting,
    Blocked,
}

impl DeskState {
    /// The state as a word on the desk and in its detail.
    pub fn word(self) -> &'static str {
        match self {
            DeskState::Idle => "idle",
            DeskState::Working => "working",
            DeskState::Waiting => "waiting",
            DeskState::Blocked => "blocked",
        }
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum BlockKind {
    System,
    Entity,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum WallKind {
    Library,
    Device,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    North,
    South,
    East,
    West,
}

/// What the document says of a desk whose code gives no description.
pub const NO_DESCRIPTION: &str = "no description in the code";

/// A desk's style: broken (hatched, no ring) when `broken` is set, else its state's ring.
pub fn ring_class(desk: &DeskRow) -> &'static str {
    if desk.broken.is_some() {
        return "rt-desk-broken";
    }
    match desk.state {
        DeskState::Working => "rt-ring-working",
        DeskState::Waiting => "rt-ring-waiting",
        DeskState::Blocked => "rt-ring-blocked",
        DeskState::Idle => "rt-ring-idle",
    }
}

/// A desk's blocks: its groups from the System view and from the Entity view.
pub fn counts(plan: &FloorPlan, desk: &str) -> (usize, usize) {
    let near = plan.blocks.iter().filter(|b| b.near.iter().any(|n| n == desk));
    near.fold((0, 0), |(s, e), b| match b.kind {
        BlockKind::System => (s + 1, e),
        BlockKind::Entity => (s, e + 1),
    })
}

/// The filter handed to the navigator when a desk is opened in the deeper tools: exactly the
/// desk's row (its `lights` and its `commits`); nothing is worked out here.
pub fn filter_of(desk: &DeskRow) -> crate::nav_types::DeskFilter {
    crate::nav_types::DeskFilter {
        piece: desk.piece.clone(),
        name: desk.name.clone(),
        systemview: desk.lights.systemview.clone(),
        entities: desk.lights.entities.clone(),
        grid: desk.lights.grid.clone(),
        commits: desk.commits.clone(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small document in the service's shape (made up for the tests; no repo's names).
    pub(crate) const SAMPLE: &str = r#"{
      "project": "p", "repo": "r", "commit": "0123456789abcdef0123456789abcdef01234567", "head": true,
      "room": {"width": 10.0, "depth": 8.0},
      "table": {"x": 5.0, "z": 4.0, "rx": 3.0, "rz": 2.0, "middle": {"width": 1.0, "depth": 0.6}},
      "programs": [{"name": "one", "started_by": "./go.sh", "runs": "runs once", "old": false, "from": 300.0, "to": 60.0}],
      "desks": [
        {"piece": "system:r/api:a", "name": "a", "description": "Does a.", "x": 5.0, "z": 1.0, "yaw": 180.0, "by_hand": false, "state": "waiting",
         "intents": 0, "broken": null, "program": "one", "folder": "a", "why": ["a door nobody crosses"],
         "lights": {"systemview": ["n1"], "entities": [], "grid": [0]}, "commits": ["c1"]},
        {"piece": "unread:r/py", "name": "py", "description": "no description in the code", "x": 1.0, "z": 4.0, "yaw": 90.0, "by_hand": true, "state": "idle",
         "intents": 0, "broken": "Python: the code ingestor cannot read it yet", "program": "one", "folder": "py", "why": [],
         "lights": {"systemview": [], "entities": [], "grid": []}, "commits": []}
      ],
      "links": [
        {"level": "between desks", "name": "Res", "from": "system:r/api:a", "to": "unread:r/py", "stream": false,
         "words": "1 part reads", "made": "a/src/lib.rs:3", "parts": ["b2 reads"]},
        {"level": "between programs", "name": "GET /x", "from": "system:r/api:a", "to": "elsewhere:http://h", "stream": false,
         "words": "1 part asks", "made": "a/src/lib.rs:9", "parts": ["b1 asks"]}
      ],
      "elsewhere": [{"name": "elsewhere:http://h", "address": "http://h", "answered_by": null}],
      "blocks": [
        {"piece": "b1", "name": "loop · every pass", "count": 3, "items": [{"piece": "i1", "name": "tick"}],
         "inner": [{"name": "tick · on events", "items": [{"piece": "i2", "name": "on_key"}, {"piece": "i3", "name": "on_up"}]}],
         "full": "loop · every pass · 3 items of a", "kind": "system", "view": "systemview", "near": ["system:r/api:a"], "x": 5.0, "z": 3.0, "intents": 0},
        {"piece": "b2", "name": "Thing", "count": 1, "items": [{"piece": "i4", "name": "Thing"}],
         "full": "Thing · 1 item of a", "kind": "entity", "view": "entities", "near": ["system:r/api:a"], "x": 5.5, "z": 3.0, "intents": 0},
        {"piece": "b3", "name": "Res · methods", "count": 1, "items": [{"piece": "i5", "name": "Res::get"}],
         "full": "Res · methods · 1 item of a", "kind": "system", "view": "systemview", "near": ["system:r/api:a"], "x": 4.5, "z": 3.0, "side": "west", "intents": 0}
      ],
      "ties": [{"from": "b1", "to": "b2", "does": "spawns"}],
      "connections": [{"resource": "res", "name": "Res", "from": "b1", "to": "b2", "door": "d"}],
      "doors": [{"name": "d", "declared_by": "system:r/api:a", "onto": "Res", "crossings": 2, "x": 5.2, "z": 2.5}],
      "walls": [{"name": "lib", "kind": "library", "wall": "north", "beside": "system:r/api:a"},
                {"name": "pointer", "kind": "device", "wall": "south", "beside": ""}],
      "entrance": {"name": "./go.sh", "wall": "west"},
      "run": null
    }"#;

    pub(crate) fn sample() -> FloorPlan {
        serde_json::from_str(SAMPLE).expect("the sample reads")
    }

    #[test]
    fn the_document_reads() {
        let p = sample();
        assert_eq!(p.desks.len(), 2);
        assert_eq!(p.desks[0].state, DeskState::Waiting);
        assert_eq!(p.walls[1].wall, Side::South);
        assert!(p.run.is_none());
        assert_eq!(p.desks[0].description, "Does a.");
        assert!(!p.links[0].between_programs() && p.links[1].between_programs());
        assert!(p.elsewhere[0].answered_by.is_none());
        assert_eq!((p.blocks[0].count, p.blocks[0].items.len(), p.blocks[0].inner[0].items.len()), (3, 1, 2));
        assert!(p.blocks[1].inner.is_empty(), "no inner boxes unless the document gives them");
        assert_eq!(p.ties[0].does.as_str(), "spawns");
        assert!(!p.blocks[0].words_west() && p.blocks[2].words_west(), "east unless the document says west");
        assert_eq!(p.table.middle, Some(MiddleRow { width: 1.0, depth: 0.6 }));
    }

    #[test]
    fn ring_class_by_state_and_broken() {
        let p = sample();
        assert_eq!(ring_class(&p.desks[0]), "rt-ring-waiting");
        assert_eq!(ring_class(&p.desks[1]), "rt-desk-broken");
        let mut d = p.desks[0].clone();
        for (s, c) in [
            (DeskState::Idle, "rt-ring-idle"),
            (DeskState::Working, "rt-ring-working"),
            (DeskState::Blocked, "rt-ring-blocked"),
        ] {
            d.state = s;
            assert_eq!(ring_class(&d), c);
        }
    }

    #[test]
    fn the_filter_is_the_desks_row() {
        let p = sample();
        let f = filter_of(&p.desks[0]);
        assert_eq!((f.piece.as_str(), f.name.as_str()), ("system:r/api:a", "a"));
        assert_eq!((f.systemview, f.entities, f.grid, f.commits), (vec!["n1".to_string()], vec![], vec![0], vec!["c1".to_string()]));
        let broken = filter_of(&p.desks[1]);
        assert!(broken.systemview.is_empty() && broken.grid.is_empty() && broken.commits.is_empty());
        // what each viewpoint lights: the system view's nodes, the grid's columns
        let sv = f_light(&p.desks[0], crate::nav_types::Viewpoint::SystemView);
        assert_eq!((sv.nodes, sv.columns), (vec!["n1".to_string()], vec![]));
        let g = f_light(&p.desks[0], crate::nav_types::Viewpoint::Grid);
        assert_eq!((g.nodes, g.columns), (vec![], vec![0]));
        assert!(filter_of(&p.desks[0]).light(crate::nav_types::Viewpoint::History).is_none());
    }

    fn f_light(d: &DeskRow, vp: crate::nav_types::Viewpoint) -> crate::nav_types::DeskLight {
        filter_of(d).light(vp).expect("a map viewpoint lights")
    }

    #[test]
    fn counts_from_the_blocks_near() {
        let p = sample();
        assert_eq!(counts(&p, "system:r/api:a"), (2, 1));
        assert_eq!(counts(&p, "unread:r/py"), (0, 0));
    }
}
