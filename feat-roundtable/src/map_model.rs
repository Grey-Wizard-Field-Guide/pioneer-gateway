//! The map file: parsing, checking, and the kind palette.

use serde::Deserialize;

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MapFile {
    pub title: Option<String>,
    pub note: Option<String>,
    /// `"outline"` for the outline layout; anything else, or none, is the layered one.
    pub layout: Option<String>,
    /// For an outline: `"in place"` lays the whole map out as one outline and draws each group's
    /// box around its nodes where they stand (for groups inside a tree); otherwise, or none,
    /// each group is laid out in a box of its own, side by side.
    pub group_boxes: Option<String>,
    /// Groups that sit beside what holds them (under it, on the left of its line), not out to
    /// the right with what it runs: things it holds that are not part of its flow.
    pub beside: Vec<String>,
    /// Roots in rows, by id: each row under the one before, the roots in a row side by side
    /// (e.g. `[["systems"], ["bevy", "dioxus"]]`: the systems above the worlds they act on).
    /// Roots in no row come after, each under the one before.
    pub root_rows: Vec<Vec<String>>,
    /// Roots in stacks, by id: each stack's roots one under the next, the stacks side by side
    /// (e.g. `[["systems:bevy", "bevy"], ["systems:dioxus", "dioxus"]]`: each engine a column).
    pub root_stacks: Vec<Vec<String>>,
    /// Nodes whose boxes sit side by side, left to right, instead of each under the one before.
    pub boxes_across: Vec<String>,
    /// Roots drawn as worlds: one box around the root and everything under it, dragged as one.
    pub worlds: Vec<String>,
    /// Worlds drawn together in one outer box (an engine: its systems and its world), dragged as one.
    pub world_groups: Vec<WorldGroup>,
    /// Nodes that hold without lines: what they hold sits in their boxes, and no line is drawn
    /// to it (e.g. a strip of systems, whose only lines are what the systems touch).
    pub quiet: Vec<String>,
    /// Filled by the page: the groups laid out left to right (a sequence runs across, not down).
    #[serde(skip)]
    pub across: std::collections::HashSet<String>,
    pub nodes: Vec<MapNode>,
    pub edges: Vec<MapEdge>,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct MapNode {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    /// Another map file this node opens into, one level down.
    #[serde(default)]
    pub opens: Option<String>,
    /// Where in the code this node comes from: `path:line`, one or more.
    #[serde(default)]
    pub source: Option<String>,
    /// Present but not in effect (a plugin turned off in this build): drawn faded.
    #[serde(default)]
    pub dim: bool,
    /// A short line on its face, after the kind (an API's surface size).
    #[serde(default)]
    pub badge: Option<String>,
    /// A table to draw inside the node, spreadsheet style.
    #[serde(default)]
    pub table: Option<Table>,
    /// The crate its code is written in.
    #[serde(default, rename = "crate")]
    pub krate: Option<String>,
    /// For a system: the entities it acts on, and how it reaches them.
    #[serde(default)]
    pub entities: Vec<EntityRef>,
    /// Start collapsed: what this node runs is hidden until it is expanded.
    #[serde(default)]
    pub collapsed: bool,
    /// Filled by [`view_of`]: how many things it runs directly, and how many are hidden now.
    #[serde(skip)]
    pub runs: usize,
    #[serde(skip)]
    pub hidden: usize,
}

impl MapNode {
    pub fn label(&self) -> &str {
        self.label.as_deref().filter(|l| !l.is_empty()).unwrap_or(&self.id)
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct EntityRef {
    pub name: String,
    /// How the system reaches it: a query, or "spawns".
    #[serde(default)]
    pub via: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct MapEdge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    /// For a relation: "push" (the actor drives it, when it runs) or "pull" (the reader takes it,
    /// on its own clock).
    #[serde(default)]
    pub drive: Option<String>,
}

/// A parsed map with its problems that are not fatal: duplicate node ids are dropped (the
/// first wins), edges naming an unknown node are skipped.
pub struct Checked {
    pub map: MapFile,
    pub warnings: Vec<String>,
}

pub fn parse(text: &str) -> Result<Checked, String> {
    let mut map: MapFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut warnings = Vec::new();
    let mut seen = std::collections::HashSet::new();
    map.nodes.retain(|n| {
        if seen.insert(n.id.clone()) {
            true
        } else {
            warnings.push(format!("duplicate node id \"{}\" (kept the first)", n.id));
            false
        }
    });
    map.edges.retain(|e| {
        let missing: Vec<&str> = [e.from.as_str(), e.to.as_str()]
            .into_iter()
            .filter(|id| !seen.contains(*id))
            .collect();
        if missing.is_empty() {
            true
        } else {
            warnings.push(format!(
                "edge {} → {} skipped: no node \"{}\"",
                e.from,
                e.to,
                missing.join("\", \"")
            ));
            false
        }
    });
    Ok(Checked { map, warnings })
}

/// Relations between nodes that are not what a node runs: drawn only while one end is selected,
/// and never folding, laying out or hiding anything. One list, used everywhere.
pub const RELATIONS: [&str; 14] = ["queues", "initializes", "handoff", "provides", "declares", "reads", "writes", "calls", "input", "output", "refers", "invokes", "renders", "pushes"];

pub fn is_relation(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| RELATIONS.contains(&k))
}

/// What a desk lights on a drawn map: the nodes it names, and each folded node or folded group
/// that stands in for one of them (folding hides what a node runs, as [`view_of`] folds it), so a
/// desk's piece folded away still shows lit through what holds it. Nothing else is lit.
pub fn desk_lit(
    map: &MapFile,
    collapsed: &std::collections::HashSet<String>,
    named: &[String],
) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet};
    let named: HashSet<&str> = named.iter().map(String::as_str).collect();
    let mut lit: HashSet<String> = named.iter().map(|s| s.to_string()).collect();
    let mut out: HashMap<&str, Vec<(&str, bool)>> = HashMap::new();
    for e in map.edges.iter().filter(|e| !is_relation(e.kind.as_deref())) {
        out.entry(e.from.as_str()).or_default().push((e.to.as_str(), e.kind.as_deref() == Some("then")));
    }
    for c in collapsed {
        let holds = match c.strip_prefix("group:") {
            Some(g) => map.nodes.iter().any(|n| n.group.as_deref() == Some(g) && named.contains(n.id.as_str())),
            None => {
                let mut stack: Vec<&str> =
                    out.get(c.as_str()).map(|v| v.iter().filter(|(_, then)| !then).map(|(w, _)| *w).collect()).unwrap_or_default();
                let mut seen: HashSet<&str> = HashSet::new();
                let mut found = false;
                while let Some(v) = stack.pop() {
                    if v == c.as_str() || !seen.insert(v) {
                        continue;
                    }
                    if named.contains(v) {
                        found = true;
                        break;
                    }
                    if let Some(next) = out.get(v) {
                        stack.extend(next.iter().map(|(w, _)| *w));
                    }
                }
                found
            }
        };
        if holds {
            lit.insert(c.clone());
        }
    }
    lit
}

/// The colour for a kind: a hue from a hash of the text, so the same kind gets the same
/// colour in every map and across reloads.
pub fn kind_color(kind: Option<&str>) -> String {
    let Some(kind) = kind.filter(|k| !k.is_empty()) else {
        return "#8a93a3".to_string();
    };
    if kind == "initializes" {
        return "#ff3fd1".to_string();
    }
    // A step handing code to what will run it: drawn only while one end is selected.
    if kind == "handoff" {
        return "#ff8a3d".to_string();
    }
    // Who provides, reads and writes a resource: drawn only while one end is selected.
    match kind {
        "provides" => return "#6fd08c".to_string(),
        "declares" => return "#c792ea".to_string(),
        // the scheduler holding its resources box: a plain line
        "holds" => return "#8a93a3".to_string(),
        "reads" => return "#5ec8f2".to_string(),
        "writes" => return "#f2d25e".to_string(),
        // a device's signal into our code, and our code's output to a device
        "input" => return "#4fe0b0".to_string(),
        "output" => return "#ffb86b".to_string(),
        // one entity naming another (a component holding an `Entity`)
        "refers" => return "#9aa8ff".to_string(),
        // a system running one of an object's methods (the method runs inside it)
        "invokes" => return "#ff9f5a".to_string(),
        // a component rendering another: mounts it once, keeps it, re-runs it on new props
        "renders" => return "#b8e986".to_string(),
        // one system pushing to another (a channel): the change wakes the receiver
        "pushes" => return "#ff6b9a".to_string(),
        _ => {}
    }
    // A crate of ours: packaging, drawn as a crate, in a colour no hashed kind lands on.
    if kind == "crate" {
        return "#d9a45b".to_string();
    }
    // A system earns its own loop and stands out; a function is quieter.
    match kind {
        "system" => return "#38bdf8".to_string(),
        "function" => return "#8fbf7a".to_string(),
        "syntax tree (shape)" => return "#f2b134".to_string(),
        "SCIP index (meaning)" => return "#38bdf8".to_string(),
        "input" => return "#c0c7d2".to_string(),
        _ => {}
    }
    let mut h: u32 = 0x811c_9dc5;
    for b in kind.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    // Spread with the golden angle so near hashes do not land on near hues.
    let hue = (h as f64 * 137.508) % 360.0;
    format!("hsl({hue:.0}, 70%, 64%)")
}

/// The map as drawn: everything a collapsed node runs, all the way down, is left out. What
/// comes after a collapsed node in its sequence (a `then` edge out of it) stays.
pub fn view_of(map: &MapFile, collapsed: &std::collections::HashSet<String>) -> MapFile {
    use std::collections::{HashMap, HashSet};
    let mut out: HashMap<&str, Vec<(&str, bool)>> = HashMap::new();
    // Folding follows what a node runs and what comes after it; a `queues` edge is not
    // ownership, so folding never hides what was queued.
    for e in map.edges.iter().filter(|e| !is_relation(e.kind.as_deref())) {
        let then = e.kind.as_deref() == Some("then");
        out.entry(e.from.as_str()).or_default().push((e.to.as_str(), then));
    }
    let mut hidden: HashSet<String> = HashSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for c in collapsed {
        let mut stack: Vec<&str> = out
            .get(c.as_str())
            .map(|v| v.iter().filter(|(_, then)| !then).map(|(w, _)| *w).collect())
            .unwrap_or_default();
        let mut mine: HashSet<&str> = HashSet::new();
        while let Some(v) = stack.pop() {
            if v == c.as_str() || !mine.insert(v) {
                continue;
            }
            if let Some(next) = out.get(v) {
                stack.extend(next.iter().map(|(w, _)| *w));
            }
        }
        counts.insert(c.clone(), mine.len());
        hidden.extend(mine.into_iter().map(str::to_string));
    }
    let mut view = map.clone();
    view.nodes.retain(|n| !hidden.contains(&n.id));
    view.edges
        .retain(|e| !hidden.contains(&e.from) && !hidden.contains(&e.to));

    // A folded group ("group:<name>" in the set) becomes one node standing in for all of its
    // members: edges from outside land on it, edges inside it go.
    for entry in collapsed {
        let Some(name) = entry.strip_prefix("group:") else { continue };
        let members: HashSet<String> = view
            .nodes
            .iter()
            .filter(|n| n.group.as_deref() == Some(name))
            .map(|n| n.id.clone())
            .collect();
        if members.is_empty() {
            continue;
        }
        let at = view.nodes.iter().position(|n| members.contains(&n.id)).unwrap_or(0);
        view.nodes.retain(|n| !members.contains(&n.id));
        view.nodes.insert(
            at.min(view.nodes.len()),
            MapNode {
                id: entry.clone(),
                label: Some(name.to_string()),
                kind: Some("group".to_string()),
                note: Some(format!("{} nodes folded into one", members.len())),
                // a group beside its holder stays where it was: folded, in its own box
                group: map.beside.contains(&name.to_string()).then(|| name.to_string()),
                opens: None,
                source: None,
                badge: None,
                dim: false,
                table: None,
                krate: None,
                entities: Vec::new(),
                collapsed: false,
                runs: 0,
                hidden: members.len(),
            },
        );
        let mut seen = HashSet::new();
        let edges = std::mem::take(&mut view.edges);
        for mut e in edges {
            let (f, t) = (members.contains(&e.from), members.contains(&e.to));
            if f && t {
                continue;
            }
            if f {
                e.from = entry.clone();
            }
            if t {
                e.to = entry.clone();
            }
            if seen.insert((e.from.clone(), e.to.clone(), e.kind.clone())) {
                view.edges.push(e);
            }
        }
    }
    for n in view.nodes.iter_mut() {
        n.runs = out
            .get(n.id.as_str())
            .map(|v| v.iter().filter(|(_, then)| !then).count())
            .unwrap_or(0);
        if !n.id.starts_with("group:") {
            n.hidden = if collapsed.contains(&n.id) { counts.get(&n.id).copied().unwrap_or(0) } else { 0 };
        }
    }
    view
}

/// Separates the parts of a composed bundle: the root map's text, then one part per opened map,
/// `parent id \u{1} parent label \u{1} text`.
pub const PART: char = '\u{0}';
pub const FIELD: char = '\u{1}';

/// A map with every map its nodes open pulled into the same graph. An opened map's nodes and
/// groups are prefixed with the node that opens it; the node runs the opened map's roots and
/// starts folded, so the graph reads as before until it is expanded.
pub fn parse_composed(bundle: &str) -> Result<Checked, String> {
    let mut parts = bundle.split(PART);
    let root = parts.next().unwrap_or_default();
    let mut checked = parse(root)?;
    for part in parts {
        let mut f = part.splitn(3, FIELD);
        let (Some(pid), Some(plabel), Some(text)) = (f.next(), f.next(), f.next()) else { continue };
        let child = match parse(text) {
            Ok(c) => c,
            Err(e) => {
                checked.warnings.push(format!("opened by {pid}: {e}"));
                continue;
            }
        };
        let ns = |id: &str| format!("{pid}/{id}");
        let has_in: std::collections::HashSet<&str> = child.map.edges.iter().map(|e| e.to.as_str()).collect();
        let roots: Vec<String> = child
            .map
            .nodes
            .iter()
            .filter(|n| !has_in.contains(n.id.as_str()))
            .map(|n| ns(&n.id))
            .collect();
        for mut n in child.map.nodes {
            n.id = ns(&n.id);
            n.group = n.group.map(|g| {
                if g.starts_with(plabel) { g } else { format!("{plabel} · {g}") }
            });
            checked.map.nodes.push(n);
        }
        for mut e in child.map.edges {
            e.from = ns(&e.from);
            e.to = ns(&e.to);
            checked.map.edges.push(e);
        }
        for r in roots {
            checked.map.edges.push(MapEdge { from: pid.to_string(), to: r, label: None, kind: Some("runs".into()), drive: None });
        }
        if let Some(parent) = checked.map.nodes.iter_mut().find(|n| n.id == pid) {
            parent.collapsed = true;
        }
        checked.warnings.extend(child.warnings.into_iter().map(|w| format!("{plabel}: {w}")));
    }
    Ok(checked)
}

/// A spreadsheet drawn inside one node.
#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Table {
    /// the top-left cell
    pub corner: String,
    pub columns: Vec<TableHead>,
    pub rows: Vec<TableRow>,
    /// what the marks mean, shown above the table
    pub legend: Vec<LegendEntry>,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LegendEntry {
    /// a cell mark ("W") drawn as that cell class, or empty for a plain line
    pub short: String,
    pub access: String,
    pub text: String,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TableHead {
    pub label: String,
    /// the group it sits under in a spanning header row (where the system lives)
    pub group: Option<String>,
    pub kind: String,
    pub note: String,
    /// a question the table raises about it ("writes nothing")
    pub flag: Option<String>,
    /// a system's field flow: each output (type, field) and the (type, field)s it comes from
    pub flow: Vec<FlowEntry>,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct FlowEntry {
    pub out: (String, String),
    pub from: Vec<(String, String)>,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TableRow {
    pub label: String,
    pub kind: String,
    pub note: String,
    pub flag: Option<String>,
    /// a heading row that splits the table (a world)
    pub section: bool,
    /// a heading row inside a section (an identity: the entity or owner the rows below belong to)
    pub subsection: bool,
    /// the data's type (and any it is matched with), for following a system's field flow
    pub types: Vec<String>,
    pub cells: Vec<Option<TableCell>>,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TableCell {
    /// what the cell shows: "W", "R", "RW", "C"
    pub short: String,
    /// its class: writes, reads, reads-writes, creates
    pub access: String,
    /// the fields it writes or reads, where known (empty: the whole)
    pub fields: Vec<String>,
    pub note: String,
}

#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default)]
pub struct WorldGroup {
    pub label: String,
    /// the roots of the worlds it holds
    pub roots: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// A made-up map: `a` runs `b`, `b` runs `c`; `d` stands alone in group `g` with `e`.
    fn map() -> MapFile {
        serde_json::from_str(
            r#"{"nodes": [{"id": "a"}, {"id": "b"}, {"id": "c"}, {"id": "d", "group": "g"}, {"id": "e", "group": "g"}],
                "edges": [{"from": "a", "to": "b"}, {"from": "b", "to": "c"}, {"from": "a", "to": "d", "kind": "reads"}]}"#,
        )
        .expect("the map reads")
    }

    fn set(xs: &[&str]) -> HashSet<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_desk_lights_its_nodes_and_what_folds_them() {
        let m = map();
        let named = vec!["c".to_string(), "d".to_string()];
        assert_eq!(desk_lit(&m, &HashSet::new(), &named), set(&["c", "d"]), "unfolded: only what it names");
        // `a` folded hides `b` and `c`: it stands in for `c`, so it is lit
        assert_eq!(desk_lit(&m, &set(&["a"]), &named), set(&["a", "c", "d"]));
        // a relation (`reads`) is not holding: `b` folded holds only `c`
        assert_eq!(desk_lit(&m, &set(&["b"]), &["d".to_string()]), set(&["d"]));
        // a folded group with one of the desk's nodes in it is lit
        assert_eq!(desk_lit(&m, &set(&["group:g"]), &named), set(&["c", "d", "group:g"]));
        assert_eq!(desk_lit(&m, &set(&["group:g"]), &["c".to_string()]), set(&["c"]));
    }
}
