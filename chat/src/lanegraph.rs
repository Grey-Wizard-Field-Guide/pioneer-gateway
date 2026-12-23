//! One lane graph for the thread's who-did-what and the Git widget's history (turn 36).
//!
//! Nodes come in order, top to bottom; each names the nodes it continues into below it (`parents`,
//! as git does for a commit). A node's first parent continues its lane; any other parent forks a
//! lane to it (a merge parent in git, a sub-agent sent by the supervisor). A lane that reaches a node
//! already awaited elsewhere joins it (a merge back). Pure; `components::lane_gutter` draws a row.

/// How a node is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dot {
    Filled,
    /// A merge commit, a sub-agent's result, a folded run.
    Hollow,
    /// A node with no dot (the person's prompt starts the supervisor's line).
    None,
    /// No node at all: lanes pass through (a count line, a row between).
    Gap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphNode {
    pub id: String,
    pub colour: String,
    pub parents: Vec<String>,
    pub dot: Dot,
}

/// One row's drawing: the node's lane and colour, and the lanes through, into and out of it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphRow {
    pub lane: usize,
    pub colour: String,
    pub through: Vec<(usize, String)>,
    pub into: Vec<(usize, String)>,
    pub out: Vec<(usize, String)>,
    pub width: usize,
    pub gap: bool,
}

/// Lay the nodes out in lanes.
pub fn layout(nodes: &[GraphNode]) -> Vec<GraphRow> {
    use std::collections::HashMap;
    let colour_of: HashMap<&str, &str> = nodes.iter().map(|n| (n.id.as_str(), n.colour.as_str())).collect();
    // Each lane: the node it awaits, and the colour it is drawn in.
    let mut lanes: Vec<Option<(String, String)>> = Vec::new();
    let mut rows = Vec::with_capacity(nodes.len());
    for n in nodes {
        if n.dot == Dot::Gap {
            let through: Vec<(usize, String)> = lanes.iter().enumerate().filter_map(|(i, l)| l.as_ref().map(|(_, c)| (i, c.clone()))).collect();
            let width = through.iter().map(|t| t.0 + 1).max().unwrap_or(1);
            rows.push(GraphRow { lane: 0, colour: String::new(), through, into: vec![], out: vec![], width, gap: true });
            continue;
        }
        let awaited = |l: &Option<(String, String)>| l.as_ref().is_some_and(|(id, _)| *id == n.id);
        let lane = match lanes.iter().position(awaited) {
            Some(i) => i,
            None => match lanes.iter().position(|l| l.is_none()) {
                Some(i) => i,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };
        let into: Vec<(usize, String)> = lanes.iter().enumerate().filter(|(_, l)| awaited(l)).map(|(i, l)| (i, l.as_ref().unwrap().1.clone())).collect();
        let through: Vec<(usize, String)> = lanes
            .iter()
            .enumerate()
            .filter(|(i, l)| *i != lane && l.is_some() && !awaited(l))
            .map(|(i, l)| (i, l.as_ref().unwrap().1.clone()))
            .collect();
        for (i, _) in &into {
            lanes[*i] = None;
        }
        let mut out = Vec::new();
        for (k, p) in n.parents.iter().enumerate() {
            // The edge keeps the node's colour to its first parent, and takes the parent's to others.
            let colour = if k == 0 { n.colour.clone() } else { colour_of.get(p.as_str()).map(|c| c.to_string()).unwrap_or_else(|| n.colour.clone()) };
            if let Some(i) = lanes.iter().position(|l| l.as_ref().is_some_and(|(id, _)| id == p)) {
                out.push((i, colour));
                continue;
            }
            let i = if k == 0 && lanes[lane].is_none() {
                lane
            } else {
                match lanes.iter().enumerate().position(|(j, l)| l.is_none() && j != lane) {
                    Some(j) => j,
                    None => {
                        lanes.push(None);
                        lanes.len() - 1
                    }
                }
            };
            // A lane takes the colour of the node it leads to, unless it continues this one.
            let lane_colour = if k == 0 { n.colour.clone() } else { colour.clone() };
            lanes[i] = Some((p.clone(), lane_colour));
            out.push((i, colour));
        }
        while lanes.last().is_some_and(|l| l.is_none()) {
            lanes.pop();
        }
        let width = through.iter().chain(&into).chain(&out).map(|t| t.0).chain([lane]).max().unwrap_or(0) + 1;
        rows.push(GraphRow { lane, colour: n.colour.clone(), through, into, out, width, gap: false });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: &str, colour: &str, parents: &[&str]) -> GraphNode {
        GraphNode { id: id.into(), colour: colour.into(), parents: parents.iter().map(|p| p.to_string()).collect(), dot: Dot::Filled }
    }
    fn lanes(r: &[(usize, String)]) -> Vec<usize> {
        r.iter().map(|x| x.0).collect()
    }

    #[test]
    fn git_a_branch_and_its_merge() {
        // m merges x into the line b -> a (newest first).
        let rows = layout(&[n("m", "blue", &["b", "x"]), n("x", "violet", &["a"]), n("b", "blue", &["a"]), n("a", "blue", &[])]);
        assert_eq!((rows[0].lane, lanes(&rows[0].out)), (0, vec![0, 1]));
        // The merge edge takes the merged branch's colour.
        assert_eq!(rows[0].out[1].1, "violet");
        assert_eq!((rows[1].lane, lanes(&rows[1].through)), (1, vec![0]));
        assert_eq!(rows[2].lane, 0);
        assert_eq!(rows[3].into.len(), 1);
    }

    #[test]
    fn thread_two_subagents_fork_and_merge_back() {
        // The supervisor's step s1 sends A and B; their steps; both merge into s2.
        let rows = layout(&[
            n("s1", "green", &["s2", "A0", "B0"]),
            n("A0", "violet", &["A1"]),
            n("B0", "teal", &["B1"]),
            n("A1", "violet", &["s2"]),
            n("B1", "teal", &["s2"]),
            n("s2", "green", &[]),
        ]);
        // The main line stays in lane 0; A and B take lanes 1 and 2, in their colours.
        assert_eq!(lanes(&rows[0].out), vec![0, 1, 2]);
        assert_eq!(rows[0].out[1].1, "violet");
        assert_eq!(rows[0].out[2].1, "teal");
        assert_eq!((rows[1].lane, rows[2].lane), (1, 2));
        // A's last step merges into the awaited supervisor step's lane, in A's colour.
        assert_eq!(rows[3].out, vec![(0, "violet".to_string())]);
        assert_eq!(rows[5].lane, 0);
        assert!(rows.iter().all(|r| r.width <= 3));
    }

    #[test]
    fn a_gap_passes_every_lane_through() {
        let mut nodes = vec![n("s1", "green", &["A0"])];
        nodes.push(GraphNode { id: "gap".into(), colour: String::new(), parents: vec![], dot: Dot::Gap });
        nodes.push(n("A0", "violet", &[]));
        let rows = layout(&nodes);
        assert!(rows[1].gap);
        assert_eq!(rows[1].through, vec![(0, "green".to_string())]);
    }
}
