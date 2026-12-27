//! Native Dioxus + `dioxus-flow` interactive map canvas for System view, Entity view, and Grid.

use std::collections::{BTreeSet, HashMap, HashSet};

use dioxus::prelude::*;
use dioxus_flow::prelude::*;
use dioxus_flow::{FlowCore, HandleGeom, HandleKey, WorldLayer};
use feat_roundtable::{
    map_layout as layout,
    map_model::{self as model, MapFile, is_relation, kind_color},
    nav_types::{About, DeskLight, ViewPlace},
};

use super::{
    api,
    state::{Feed, MapsChanged, Tool, ToolPress, Trace},
};

const READ_ZOOM: f64 = 0.55;
const DOCK_W: f64 = 330.0;
const LEGEND_W: f64 = 160.0;

/// Inline dark-theme CSS variables passed on the `.mdb-canvas` wrapper so `dioxus-flow` stays
/// dark without defining `--*:` inside prototype CSS files.
const FLOW_DARK_THEME_STYLE: &str = "--df-bg:#0f1216;--df-node-bg:#1b2028;--df-node-color:#dde3ea;--df-node-border:#333b47;--df-accent:#7aa2ff;--df-edge:#6b7482;--df-edge-label:#b9c1cc;--df-grid:#1f252d;--df-panel-bg:#1c2129;--df-panel-border:#2a313b;--df-panel-color:#dde3ea;--df-handle-bg:#27272a;--df-handle-border:#a1a1aa;";

#[derive(Clone, PartialEq, Default, Debug)]
struct NodeData {
    kind: Option<String>,
    group: Option<String>,
    color: String,
    width: Option<f64>,
    opens: bool,
    runs: usize,
    hidden: usize,
    group_node: bool,
    opacity: f64,
    spawned: bool,
    krate: Option<String>,
    badge: Option<String>,
    dim: bool,
    table: Option<model::Table>,
}

type FlowNode = Node<NodeData>;

#[derive(Clone, Copy)]
struct Folded(Signal<HashSet<String>>);

#[derive(Clone, Copy)]
struct Linked(Signal<HashSet<String>>);

#[derive(Clone, Copy)]
struct Traced(Signal<(HashSet<String>, HashSet<String>)>);

#[derive(Clone, Copy)]
struct Across(Signal<HashSet<String>>);

#[derive(Clone, Copy)]
struct Turnable(Signal<HashSet<String>>);

#[derive(Clone, Copy)]
struct CurrentMap(Signal<Option<String>>);

#[derive(Clone, Copy)]
struct DeskLit(Signal<Option<Lit>>);

#[derive(Clone, PartialEq, Debug)]
struct Lit {
    nodes: HashSet<String>,
    columns: HashSet<usize>,
}

#[derive(Clone, Copy)]
struct TablePicks(Signal<HashMap<String, Pick>>);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pick {
    Row(usize),
    Col(usize),
    Cell(usize, usize),
}

#[derive(Clone, Copy)]
struct Selected(Signal<Option<String>>);

#[derive(Clone, PartialEq, Debug)]
struct Hop {
    step: usize,
    row: usize,
    col: usize,
    end: bool,
    fields: Vec<String>,
}

fn producer_consumer(
    e: &model::MapEdge,
    badge: &HashMap<&str, &str>,
) -> Option<(String, String)> {
    let (f, t) = (e.from.clone(), e.to.clone());
    match e.kind.as_deref()? {
        "writes" | "input" | "output" | "pushes" | "initializes" | "renders" => Some((f, t)),
        "reads" => Some((t, f)),
        "invokes" => Some(if badge.get(t.as_str()) == Some(&"writes") {
            (f, t)
        } else {
            (t, f)
        }),
        "refers" if t.starts_with("bevy-asset") => Some((t, f)),
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
fn across_key(map: &str) -> String {
    format!("mdb-across:{map}")
}

fn load_across(map: &str) -> HashSet<String> {
    #[cfg(target_arch = "wasm32")]
    {
        (|| {
            let s = web_sys::window()?.local_storage().ok()??;
            let text = s.get_item(&across_key(map)).ok()??;
            serde_json::from_str::<Vec<String>>(&text).ok()
        })()
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = map;
        HashSet::new()
    }
}

fn save_across(map: &str, groups: &HashSet<String>) {
    #[cfg(target_arch = "wasm32")]
    {
        let mut v: Vec<&String> = groups.iter().collect();
        v.sort();
        let Ok(text) = serde_json::to_string(&v) else {
            return;
        };
        if let Some(Ok(Some(s))) = web_sys::window().map(|w| w.local_storage()) {
            let _ = if v.is_empty() {
                s.remove_item(&across_key(map))
            } else {
                s.set_item(&across_key(map), &text)
            };
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (map, groups);
    }
}

#[cfg(target_arch = "wasm32")]
const DOCK_KEY: &str = "mdb-detail-open";

fn load_dock() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        (|| {
            web_sys::window()?
                .local_storage()
                .ok()??
                .get_item(DOCK_KEY)
                .ok()?
        })()
        .map(|v| v != "0")
        .unwrap_or(true)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        true
    }
}

fn save_dock(open: bool) {
    #[cfg(target_arch = "wasm32")]
    if let Some(Ok(Some(s))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = s.set_item(DOCK_KEY, if open { "1" } else { "0" });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = open;
    }
}

fn estimate(label: &str, kind: Option<&str>) -> Size {
    if matches!(kind, Some("API" | "crate")) {
        return Size::new((label.chars().count() as f64 * 10.6).max(190.0) + 50.0, 56.0);
    }
    let label_w = label.chars().count() as f64 * 8.4;
    let kind_w = kind.map(|k| k.chars().count() as f64 * 7.0).unwrap_or(0.0);
    Size::new(label_w.max(kind_w).max(90.0) + 36.0, 46.0)
}

fn size_of(node: &FlowNode) -> Size {
    node.measured
        .unwrap_or_else(|| estimate(&node.label, node.data.kind.as_deref()))
}

fn compute_positions(nodes: &[FlowNode], map: &MapFile) -> HashMap<String, Point> {
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let lnodes: Vec<layout::LNode> = nodes
        .iter()
        .map(|n| {
            let s = size_of(n);
            layout::LNode {
                boxes_across: map.boxes_across.contains(&n.id),
                beside: n.data.group.as_ref().is_some_and(|g| map.beside.contains(g)),
                group: n.data.group.clone(),
                w: s.width,
                h: s.height,
            }
        })
        .collect();
    let laid = if map.layout.as_deref() == Some("outline") {
        let oedges: Vec<(usize, usize, bool)> = map
            .edges
            .iter()
            .filter(|e| !is_relation(e.kind.as_deref()))
            .filter_map(|e| {
                let then = e.kind.as_deref() == Some("then");
                Some((*index.get(e.from.as_str())?, *index.get(e.to.as_str())?, then))
            })
            .collect();
        let across: Vec<bool> = nodes
            .iter()
            .map(|n| n.data.group.as_ref().is_some_and(|g| map.across.contains(g)))
            .collect();
        if map.group_boxes.as_deref() == Some("in place") {
            let rows: Vec<Vec<usize>> = map
                .root_rows
                .iter()
                .map(|r| r.iter().filter_map(|id| index.get(id.as_str()).copied()).collect())
                .collect();
            let stacks: Vec<Vec<usize>> = map
                .root_stacks
                .iter()
                .map(|r| r.iter().filter_map(|id| index.get(id.as_str()).copied()).collect())
                .collect();
            layout::outline_in_place(&lnodes, &oedges, &across, &rows, &stacks)
        } else {
            layout::outline(&lnodes, &oedges, &across)
        }
    } else {
        let ledges: Vec<(usize, usize)> = map
            .edges
            .iter()
            .filter_map(|e| Some((*index.get(e.from.as_str())?, *index.get(e.to.as_str())?)))
            .collect();
        layout::layout(&lnodes, &ledges)
    };
    laid.into_iter()
        .enumerate()
        .map(|(i, (x, y))| (nodes[i].id.clone(), Point::new(x, y)))
        .collect()
}

fn outline_cells(map: &MapFile) -> HashMap<&str, (usize, usize)> {
    let index: HashMap<&str, usize> = map
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let oedges: Vec<(usize, usize, bool)> = map
        .edges
        .iter()
        .filter(|e| !is_relation(e.kind.as_deref()))
        .filter_map(|e| {
            let then = e.kind.as_deref() == Some("then");
            Some((*index.get(e.from.as_str())?, *index.get(e.to.as_str())?, then))
        })
        .collect();
    let in_place = map.group_boxes.as_deref() == Some("in place");
    let groups: Vec<Option<String>> = map
        .nodes
        .iter()
        .map(|n| if in_place { None } else { n.group.clone() })
        .collect();
    let across: Vec<bool> = map
        .nodes
        .iter()
        .map(|n| n.group.as_ref().is_some_and(|g| map.across.contains(g)))
        .collect();
    if in_place {
        let lnodes: Vec<layout::LNode> = map
            .nodes
            .iter()
            .map(|n| layout::LNode {
                boxes_across: map.boxes_across.contains(&n.id),
                beside: n.group.as_ref().is_some_and(|g| map.beside.contains(g)),
                group: n.group.clone(),
                w: 1.0,
                h: 58.0,
            })
            .collect();
        let rows: Vec<Vec<usize>> = map
            .root_rows
            .iter()
            .map(|r| {
                r.iter()
                    .filter_map(|id| map.nodes.iter().position(|n| &n.id == id))
                    .collect()
            })
            .collect();
        let stacks: Vec<Vec<usize>> = map
            .root_stacks
            .iter()
            .map(|r| {
                r.iter()
                    .filter_map(|id| map.nodes.iter().position(|n| &n.id == id))
                    .collect()
            })
            .collect();
        let (col, y) = layout::in_place(&lnodes, &oedges, &across, &rows, &stacks);
        return map
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), (col[i], y[i].max(0.0) as usize)))
            .collect();
    }
    let c = layout::outline_cells(map.nodes.len(), &oedges, &groups, &across);
    map.nodes.iter().zip(c).map(|(n, c)| (n.id.as_str(), c)).collect()
}

fn build_nodes(map: &MapFile, old: &[FlowNode], reset: bool) -> Vec<FlowNode> {
    let old_by_id: HashMap<&str, &FlowNode> = old.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut nodes: Vec<FlowNode> = map
        .nodes
        .iter()
        .map(|m| {
            let data = NodeData {
                kind: m.kind.clone(),
                group: m.group.clone(),
                color: kind_color(m.kind.as_deref()),
                width: None,
                opens: m.opens.is_some(),
                runs: m.runs,
                hidden: m.hidden,
                group_node: m.id.starts_with("group:"),
                opacity: 1.0,
                spawned: !m.id.starts_with("group:")
                    && map
                        .edges
                        .iter()
                        .any(|e| e.kind.as_deref() == Some("initializes") && e.to == m.id),
                krate: m.krate.clone(),
                badge: m.badge.clone(),
                dim: m.dim,
                table: m.table.clone(),
            };
            let mut node = Node::with_data(m.id.clone(), m.label(), (0.0, 0.0), data)
                .sides(Side::Left, Side::Right);
            if let Some(prev) = old_by_id.get(m.id.as_str()) {
                node.position = prev.position;
                node.selected = prev.selected;
                if prev.label == node.label && prev.data.kind == node.data.kind {
                    node.measured = prev.measured;
                }
            }
            node
        })
        .collect();

    if map.layout.as_deref() == Some("outline") {
        let cells = outline_cells(map);
        let in_place = map.group_boxes.as_deref() == Some("in place");
        let key = |g: &Option<String>| if in_place { None } else { g.clone() };
        let mut col_w: HashMap<(Option<String>, usize), f64> = HashMap::new();
        for n in &nodes {
            if let Some(&(c, _)) = cells.get(n.id.as_str()) {
                let w = estimate(&n.label, n.data.kind.as_deref()).width;
                let e = col_w.entry((key(&n.data.group), c)).or_insert(0.0);
                *e = e.max(w);
            }
        }
        for n in nodes.iter_mut() {
            if let Some(&(c, _)) = cells.get(n.id.as_str()) {
                let w = col_w[&(key(&n.data.group), c)];
                n.data.width = Some(w);
                n.measured = Some(Size::new(w, size_of(n).height));
            }
        }
    }

    let laid = compute_positions(&nodes, map);
    let kept: Vec<Rect> = nodes
        .iter()
        .filter(|n| !reset && old_by_id.contains_key(n.id.as_str()))
        .map(|n| Rect::from_points(n.position, size_of(n)))
        .collect();
    let row = 58.0 + layout::ROW_GAP;
    let mut placed = kept.clone();
    for node in nodes.iter_mut() {
        let is_kept = !reset && old_by_id.contains_key(node.id.as_str());
        if is_kept {
            continue;
        }
        let mut pos = laid[&node.id];
        if !reset {
            let size = size_of(node);
            let mut guard = 0;
            while guard < 200
                && placed
                    .iter()
                    .any(|r| r.expanded(16.0).intersects(Rect::from_points(pos, size)))
            {
                pos.y += row;
                guard += 1;
            }
            placed.push(Rect::from_points(pos, size));
        }
        node.position = pos;
    }
    nodes
}

fn undrawn(kind: &str) -> bool {
    kind != "queues" && is_relation(Some(kind))
}

fn build_edges(map: &MapFile) -> Vec<Edge> {
    let outline = map.layout.as_deref() == Some("outline");
    let in_place = outline && map.group_boxes.as_deref() == Some("in place");
    let cells = if outline { outline_cells(map) } else { HashMap::new() };
    let group: HashMap<&str, Option<&String>> = map
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.group.as_ref()))
        .collect();
    let mut into_box: HashSet<(&str, &String)> = HashSet::new();
    let drawn: Vec<bool> = map
        .edges
        .iter()
        .map(|e| {
            if !in_place || e.kind.as_deref() == Some("then") {
                return true;
            }
            match (
                group.get(e.from.as_str()).copied().flatten(),
                group.get(e.to.as_str()).copied().flatten(),
            ) {
                (a, Some(b)) if a != Some(b) => into_box.insert((e.from.as_str(), b)),
                _ => true,
            }
        })
        .collect();
    map.edges
        .iter()
        .enumerate()
        .filter(|(i, _)| drawn[*i])
        .filter(|(_, e)| !e.kind.as_deref().is_some_and(undrawn))
        .filter(|(_, e)| {
            !group
                .get(e.to.as_str())
                .copied()
                .flatten()
                .is_some_and(|g| map.beside.contains(g))
        })
        .filter(|(_, e)| !(map.quiet.contains(&e.from) && !is_relation(e.kind.as_deref())))
        .map(|(i, e)| {
            let mut edge = Edge::new(e.from.clone(), e.to.clone()).id(format!("e{i}"));
            let group_of = |id: &str| {
                map.nodes
                    .iter()
                    .find(|n| n.id == id)
                    .and_then(|n| n.group.clone())
            };
            let across = group_of(&e.from) != group_of(&e.to);
            let from_across =
                in_place && group_of(&e.from).is_some_and(|g| map.across.contains(&g));
            let sideways = !across && group_of(&e.from).is_some_and(|g| map.across.contains(&g));
            if from_across && e.kind.as_deref() != Some("then") {
                edge = edge
                    .source_handle("back-out")
                    .target_handle("back-in")
                    .kind(EdgeKind::SmoothStep);
            } else if sideways {
            } else if in_place && e.kind.as_deref() != Some("then") {
                edge = edge.kind(EdgeKind::SmoothStep);
            } else if outline && e.kind.as_deref() == Some("then") && across {
                edge = edge
                    .source_handle("seq-out")
                    .target_handle("back-in")
                    .class("mdb-cross");
            } else if outline && e.kind.as_deref() == Some("then") {
                let back = match (cells.get(e.from.as_str()), cells.get(e.to.as_str())) {
                    (Some(a), Some(b)) => b.1 <= a.1,
                    _ => false,
                };
                edge = if back {
                    edge.source_handle("back-out")
                        .target_handle("back-in")
                        .kind(EdgeKind::SmoothStep)
                } else {
                    edge.source_handle("seq-out")
                        .target_handle("seq-in")
                        .kind(EdgeKind::Straight)
                };
            }
            if let Some(label) = e.label.as_deref().filter(|l| !l.is_empty()) {
                edge = edge.label(label);
            }
            let dash = if e.kind.as_deref() == Some("queues") {
                " stroke-dasharray: 6 5;"
            } else {
                ""
            };
            edge.style(format!(
                "stroke: {}; stroke-width: 1.8;{dash}",
                kind_color(e.kind.as_deref())
            ))
        })
        .collect()
}

#[component]
pub fn MapCanvas(
    path: String,
    place: Signal<ViewPlace>,
    about: Signal<Option<About>>,
    desk: Option<DeskLight>,
    escape_tick: Signal<u64>,
) -> Element {
    let mut place = place;
    let mut about = about;
    let start = use_hook(|| place.peek().clone());
    let mut nodes = use_signal(Vec::<FlowNode>::new);
    let mut edges = use_signal(Vec::<Edge>::new);
    let mut map = use_signal(|| None::<MapFile>);
    let mut error = use_signal(|| None::<String>);
    let mut warnings = use_signal(Vec::<String>::new);
    let mut files = use_signal(Vec::<String>::new);
    let mut chosen = use_signal(|| Some(path.clone()));
    let mut selected = use_signal(|| None::<String>);
    use_context_provider(|| Selected(selected));

    // Escape forwarded cleanly from pane keyboard handler clears local selection.
    let mut seen_esc = use_signal(|| *escape_tick.peek());
    use_effect(move || {
        let n = *escape_tick.read();
        if n != *seen_esc.peek() {
            seen_esc.set(n);
            selected.set(None);
        }
    });

    let mut pending = use_signal(|| {
        let s = start.clone();
        s.selected.filter(|_| s.reveal).map(|id| (path.clone(), id))
    });
    let mut restore = use_signal(|| start.selected.clone().filter(|_| !start.reveal));
    let mut restore_view = use_signal(|| start.viewport.filter(|_| !start.reveal));
    let mut placed = use_signal(|| false);

    let feed_maps = use_context::<Feed>().maps;
    let maps_changed = use_context::<MapsChanged>().0;
    let mut gone_map = use_signal(|| None::<String>);
    let mut dock_open = use_signal(load_dock);
    let mut trail = use_signal(Vec::<String>::new);
    let mut collapsed = use_context_provider(|| Folded(Signal::new(HashSet::<String>::new()))).0;
    let mut across = use_context_provider(|| Across(Signal::new(HashSet::<String>::new()))).0;
    use_context_provider(|| CurrentMap(chosen));

    let desk_for_lit = desk.clone();
    let from_desk = desk.as_ref().is_some_and(|d| !d.nodes.is_empty());
    let from_desk_cols = desk
        .as_ref()
        .is_some_and(|d| d.nodes.is_empty() && !d.columns.is_empty());
    let desk_col_indices: Vec<usize> = desk
        .as_ref()
        .map(|d| d.columns.iter().map(|&c| c as usize).collect())
        .unwrap_or_default();

    let mut desk_lit = use_context_provider(|| DeskLit(Signal::new(None))).0;
    use_effect(move || {
        let folded = collapsed.read().clone();
        let m = map.read();
        let lit = match (desk_for_lit.as_ref(), m.as_ref()) {
            (Some(d), Some(m)) => Some(Lit {
                nodes: model::desk_lit(m, &folded, &d.nodes),
                columns: d.columns.iter().map(|c| *c as usize).collect(),
            }),
            _ => None,
        };
        if *desk_lit.peek() != lit {
            desk_lit.set(lit);
        }
    });

    let mut turnable = use_context_provider(|| Turnable(Signal::new(HashSet::<String>::new()))).0;
    use_effect(move || {
        let m = map.read();
        let mut t = HashSet::new();
        if let Some(m) = m.as_ref() {
            let mut count: HashMap<&str, usize> = HashMap::new();
            for n in &m.nodes {
                if let Some(g) = &n.group {
                    *count.entry(g.as_str()).or_default() += 1;
                }
            }
            let holds: HashSet<&str> = m
                .edges
                .iter()
                .filter(|e| !(e.kind.as_deref() == Some("then") || is_relation(e.kind.as_deref())))
                .map(|e| e.from.as_str())
                .collect();
            for n in &m.nodes {
                if let Some(g) = &n.group
                    && (count[g.as_str()] > 1 || holds.contains(n.id.as_str()))
                {
                    t.insert(g.clone());
                }
            }
        }
        if *turnable.peek() != t {
            turnable.set(t);
        }
    });

    let mut drawn_across = use_signal(HashSet::<String>::new);
    let mut linked = use_context_provider(|| Linked(Signal::new(HashSet::<String>::new()))).0;
    let mut traced = use_context_provider(|| {
        Traced(Signal::new((HashSet::<String>::new(), HashSet::<String>::new())))
    })
    .0;
    let trace_on = use_context::<Trace>().0;
    let mut table_picks = use_context_provider(|| TablePicks(Signal::new(HashMap::new()))).0;

    use_effect(move || {
        let sel = selected.read().clone();
        if table_picks.peek().keys().any(|k| Some(k) != sel.as_ref()) {
            table_picks.with_mut(|m| m.retain(|k, _| Some(k) == sel.as_ref()));
        }
    });

    use_effect(move || {
        let sel = selected.read().clone();
        let tracing = *trace_on.read();
        let m = map.read();
        let (up, down, chain): (HashSet<String>, HashSet<String>, Vec<usize>) =
            match (&sel, m.as_ref()) {
                (Some(id), Some(m)) if tracing => {
                    let badge: HashMap<&str, &str> = m
                        .nodes
                        .iter()
                        .filter_map(|n| Some((n.id.as_str(), n.badge.as_deref()?)))
                        .collect();
                    let flow: Vec<(usize, String, String)> = m
                        .edges
                        .iter()
                        .enumerate()
                        .filter_map(|(i, e)| producer_consumer(e, &badge).map(|(a, b)| (i, a, b)))
                        .collect();
                    let device: HashSet<&str> = m
                        .nodes
                        .iter()
                        .filter(|n| n.kind.as_deref() == Some("device"))
                        .map(|n| n.id.as_str())
                        .collect();
                    let walk = |start: &str, forward: bool| -> (HashSet<String>, Vec<usize>) {
                        let mut seen: HashSet<String> = HashSet::from([start.to_string()]);
                        let mut used = Vec::new();
                        let mut work = vec![start.to_string()];
                        while let Some(x) = work.pop() {
                            if x != start && device.contains(x.as_str()) {
                                continue;
                            }
                            for (i, a, b) in &flow {
                                let (from, to) = if forward { (a, b) } else { (b, a) };
                                if *from == x {
                                    used.push(*i);
                                    if seen.insert(to.clone()) {
                                        work.push(to.clone());
                                    }
                                }
                            }
                        }
                        seen.remove(start);
                        (seen, used)
                    };
                    let (up, mut e1) = walk(id, false);
                    let (down, e2) = walk(id, true);
                    e1.extend(e2);
                    e1.sort();
                    e1.dedup();
                    (up, down, e1)
                }
                _ => (HashSet::new(), HashSet::new(), Vec::new()),
            };
        if *traced.peek() != (up.clone(), down.clone()) {
            traced.set((up, down));
        }
        let set: HashSet<String> = match (sel, m.as_ref()) {
            (Some(id), Some(m)) => m
                .edges
                .iter()
                .filter(|e| e.kind.as_deref().is_some_and(undrawn))
                .filter_map(|e| {
                    if e.from == id {
                        Some(e.to.clone())
                    } else if e.to == id {
                        Some(e.from.clone())
                    } else {
                        None
                    }
                })
                .collect(),
            _ => HashSet::new(),
        };
        if *linked.peek() != set {
            linked.set(set);
        }
        let sel_edges: Vec<Edge> = match (selected.peek().clone(), m.as_ref()) {
            (Some(id), Some(m)) => {
                let rels = m
                    .edges
                    .iter()
                    .enumerate()
                    .filter(|(i, e)| {
                        e.kind.as_deref().is_some_and(undrawn)
                            && (e.from == id || e.to == id || chain.contains(i))
                    })
                    .map(|(_, e)| e)
                    .collect::<Vec<_>>();
                let n = rels.len();
                rels.into_iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let sel_end = if e.from == id { "from" } else { "to" };
                        let edge = Edge::new(e.from.clone(), e.to.clone())
                            .class(format!("mdb-rel lane-{i} of-{n} sel-{sel_end}"));
                        edge.id(format!("sel-{i}"))
                            .label(e.label.clone().or_else(|| e.kind.clone()).unwrap_or_default())
                            .style(match e.drive.as_deref() {
                                Some("pull") => format!(
                                    "stroke: {}; stroke-width: 1.6; stroke-dasharray: 1.5 4.5; stroke-linecap: round;",
                                    kind_color(e.kind.as_deref())
                                ),
                                _ => format!(
                                    "stroke: {}; stroke-width: 1.8; stroke-dasharray: 7 4;",
                                    kind_color(e.kind.as_deref())
                                ),
                            })
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        edges.with_mut(|v| {
            v.retain(|e| !e.id.starts_with("sel-"));
            v.extend(sel_edges);
        });
    });

    let mut group_of = use_context_provider(|| Signal::new(HashMap::<String, String>::new()));
    use_effect(move || {
        let m = map.read();
        let g: HashMap<String, String> = m
            .as_ref()
            .map(|m| {
                m.nodes
                    .iter()
                    .filter_map(|n| Some((n.id.clone(), n.group.clone()?)))
                    .collect()
            })
            .unwrap_or_default();
        if *group_of.peek() != g {
            group_of.set(g);
        }
    });

    let mut drawn_folded = use_signal(HashSet::<String>::new);
    let mut anim = use_signal(|| 0u32);
    let flow = use_flow_handle::<NodeData>();

    let fit_soon = move || {
        spawn(async move {
            api::sleep_ms(120).await;
            flow.fit_view(250);
        });
    };

    // Reactive loader: fetches map on mount, when `chosen` changes, or when SSE signals `MapsChanged`.
    let mut loaded_key = use_signal(|| None::<(String, u64)>);
    let mut last_bundle = use_signal(|| None::<String>);
    use_effect(move || {
        let want = chosen.read().clone();
        let (chg_n, chg_slug) = maps_changed.read().clone();
        let list = feed_maps.read().clone();
        if !list.is_empty() && *files.peek() != list {
            files.set(list);
        }
        let Some(name) = want else { return };
        let gone = name.starts_with("projects/")
            && !files.peek().is_empty()
            && !files.peek().contains(&name);
        if gone {
            if gone_map.peek().as_deref() != Some(name.as_str()) {
                gone_map.set(Some(name.clone()));
                error.set(Some(format!(
                    "{name}: this map is no longer in the store"
                )));
                nodes.set(Vec::new());
                edges.set(Vec::new());
                map.set(None);
                selected.set(None);
            }
            return;
        }
        if gone_map.peek().is_some() {
            gone_map.set(None);
        }
        let relevant_change =
            chg_slug.is_none_or(|s| name.starts_with(&format!("projects/{s}/")));
        let prev = loaded_key.peek().clone();
        let switched = prev.as_ref().is_none_or(|(p, _)| p != &name)
            || pending.peek().as_ref().is_some_and(|(m, _)| m == &name);
        let stale = relevant_change && prev.as_ref().is_some_and(|(_, n)| *n != chg_n);
        if !switched && !stale {
            return;
        }
        loaded_key.set(Some((name.clone(), chg_n)));
        let cols_for_frame = desk_col_indices.clone();
        spawn(async move {
            match api::fetch_composed_map(&name).await {
                Ok(text) => {
                    if !switched && last_bundle.peek().as_deref() == Some(text.as_str()) {
                        return;
                    }
                    last_bundle.set(Some(text.clone()));
                    match model::parse_composed(&text) {
                        Ok(checked) => {
                            let old = if switched {
                                Vec::new()
                            } else {
                                nodes.peek().clone()
                            };
                            let want_id = pending
                                .peek()
                                .clone()
                                .filter(|(m, _)| m == &name)
                                .map(|(_, id)| id);
                            let back = if switched { restore.peek().clone() } else { None };
                            if switched && back.is_some() {
                                restore.set(None);
                            }
                            let focus = want_id.clone().or(back);
                            if switched {
                                let mut defaults: HashSet<String> = checked
                                    .map
                                    .nodes
                                    .iter()
                                    .filter(|n| n.collapsed)
                                    .map(|n| n.id.clone())
                                    .collect();
                                if let Some(id) = focus.as_ref() {
                                    let mut cur = vec![id.clone()];
                                    let mut seen = HashSet::new();
                                    while let Some(c) = cur.pop() {
                                        for e in checked.map.edges.iter().filter(|e| {
                                            e.to == c
                                                && e.kind.as_deref() != Some("then")
                                                && !is_relation(e.kind.as_deref())
                                        }) {
                                            if seen.insert(e.from.clone()) {
                                                defaults.remove(&e.from);
                                                cur.push(e.from.clone());
                                            }
                                        }
                                    }
                                }
                                drawn_folded.set(defaults.clone());
                                let a = load_across(&name);
                                drawn_across.set(a.clone());
                                across.set(a);
                                collapsed.set(defaults);
                            }
                            let mut view = model::view_of(&checked.map, &collapsed.peek());
                            view.across = across.peek().clone();
                            let mut new_nodes = build_nodes(&view, &old, switched);
                            let found = focus.as_ref().and_then(|id| {
                                new_nodes.iter_mut().find(|n| &n.id == id).map(|n| {
                                    n.selected = true;
                                    n.id.clone()
                                })
                            });
                            if want_id.is_some() {
                                pending.set(None);
                                place.with_mut(|p| p.reveal = false);
                            }
                            if let (Some(id), None) = (found.clone(), want_id.as_ref()) {
                                selected.set(Some(id));
                            } else if let Some(id) = found {
                                selected.set(Some(id.clone()));
                                spawn(async move {
                                    api::sleep_ms(350).await;
                                    if let Some(n) = nodes.peek().iter().find(|n| n.id == id) {
                                        let size = n.measured.or(n.size);
                                        let (w, h) = size
                                            .map(|s| (s.width, s.height))
                                            .unwrap_or((0.0, 0.0));
                                        if let Some(core) = flow.core() {
                                            if let Some(v) = flow.viewport() {
                                                flow.set_viewport(
                                                    Viewport::new(v.x, v.y, v.zoom.max(1.0)),
                                                    0,
                                                );
                                            }
                                            core.center_on(
                                                Point::new(
                                                    n.position.x + w / 2.0,
                                                    n.position.y + h / 2.0,
                                                ),
                                                300,
                                            );
                                        }
                                    }
                                    api::sleep_ms(350).await;
                                    placed.set(true);
                                });
                            } else if switched {
                                selected.set(None);
                            } else if selected
                                .peek()
                                .as_ref()
                                .is_some_and(|s| !new_nodes.iter().any(|n| &n.id == s))
                            {
                                selected.set(None);
                            }
                            nodes.set(new_nodes);
                            edges.set(build_edges(&view));
                            map.set(Some(checked.map));
                            warnings.set(checked.warnings);
                            error.set(None);

                            if switched && want_id.is_none() && from_desk {
                                restore_view.set(None);
                                spawn(async move {
                                    api::sleep_ms(160).await;
                                    let lit = desk_lit.peek().clone();
                                    let rects: Vec<Rect> = lit
                                        .map(|l| {
                                            nodes
                                                .peek()
                                                .iter()
                                                .filter(|n| {
                                                    l.nodes.contains(&n.id)
                                                        && n.data.kind.as_deref() != Some("crate")
                                                })
                                                .map(|n| Rect::from_points(n.position, size_of(n)))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    let bounds = rects.iter().copied().reduce(|a, b| a.union(&b));
                                    match (bounds, flow.core()) {
                                        (Some(r), Some(core)) => {
                                            let box_ = *core.container.peek();
                                            let free = (box_.width
                                                - LEGEND_W
                                                - if *dock_open.peek() { DOCK_W } else { 0.0 })
                                            .max(box_.width / 2.0);
                                            let fits = ((free / r.width.max(1.0))
                                                .min(box_.height / r.height.max(1.0)))
                                                * 0.88;
                                            let z = if fits >= READ_ZOOM {
                                                fits.min(1.2)
                                            } else {
                                                READ_ZOOM
                                            };
                                            let cx = r.x + r.width / 2.0;
                                            let cy = r.y + r.height / 2.0;
                                            core.set_viewport(
                                                Viewport::new(
                                                    LEGEND_W + free / 2.0 - cx * z,
                                                    box_.height / 2.0 - cy * z,
                                                    z,
                                                ),
                                                250,
                                            );
                                        }
                                        _ => flow.fit_view(250),
                                    }
                                    api::sleep_ms(300).await;
                                    placed.set(true);
                                });
                            } else if switched && want_id.is_none() && from_desk_cols {
                                // Pure geometry framing for Grid desk columns (zero DOM queries).
                                restore_view.set(None);
                                let cols = cols_for_frame.clone();
                                spawn(async move {
                                    api::sleep_ms(180).await;
                                    if let (Some(tnode), Some(core)) = (
                                        nodes.peek().iter().find(|n| n.data.table.is_some()),
                                        flow.core(),
                                    ) && !cols.is_empty()
                                    {
                                        let min_c = *cols.iter().min().unwrap_or(&0) as f64;
                                        let max_c = *cols.iter().max().unwrap_or(&0) as f64;
                                        let left = tnode.position.x + 220.0 + min_c * 34.0;
                                        let right = tnode.position.x + 220.0 + (max_c + 1.0) * 34.0;
                                        let box_ = *core.container.peek();
                                        let free = (box_.width
                                            - LEGEND_W
                                            - if *dock_open.peek() { DOCK_W } else { 0.0 })
                                        .max(box_.width / 2.0);
                                        let z = ((free * 0.9) / (right - left).max(1.0))
                                            .clamp(READ_ZOOM, 1.2);
                                        let cx = (left + right) / 2.0;
                                        core.set_viewport(
                                            Viewport::new(
                                                LEGEND_W + free / 2.0 - cx * z,
                                                24.0 - tnode.position.y * z,
                                                z,
                                            ),
                                            250,
                                        );
                                    } else {
                                        flow.fit_view(250);
                                    }
                                    api::sleep_ms(300).await;
                                    placed.set(true);
                                });
                            } else if switched && want_id.is_none() {
                                let back_view = *restore_view.peek();
                                match back_view {
                                    Some((x, y, zoom)) => {
                                        restore_view.set(None);
                                        spawn(async move {
                                            api::sleep_ms(120).await;
                                            flow.set_viewport(Viewport::new(x, y, zoom), 0);
                                            placed.set(true);
                                        });
                                    }
                                    None => {
                                        fit_soon();
                                        spawn(async move {
                                            api::sleep_ms(350).await;
                                            placed.set(true);
                                        });
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if switched {
                                nodes.set(Vec::new());
                                edges.set(Vec::new());
                                map.set(None);
                                warnings.set(Vec::new());
                            }
                            error.set(Some(format!("{name}: {e}")));
                        }
                    }
                }
                Err(e) => {
                    error.set(Some(format!("{name}: {}", e.display_line())));
                }
            }
        });
    });

    // Fold / unfold / orientation re-layout animation.
    use_effect(move || {
        let folded = collapsed.read().clone();
        let sideways = across.read().clone();
        let Some(m) = map.peek().clone() else { return };
        let before = drawn_folded.peek().clone();
        let before_across = drawn_across.peek().clone();
        if folded == before && sideways == before_across {
            return;
        }
        drawn_folded.set(folded.clone());
        drawn_across.set(sideways.clone());
        let mut view = model::view_of(&m, &folded);
        view.across = sideways.clone();
        let old = nodes.peek().clone();
        let target = build_nodes(&view, &old, true);
        let new_edges = build_edges(&view);

        let toggled = folded
            .symmetric_difference(&before)
            .next()
            .cloned()
            .or_else(|| {
                sideways
                    .symmetric_difference(&before_across)
                    .next()
                    .map(|g| format!("group:{g}"))
            });
        let old_pos: HashMap<String, Point> =
            old.iter().map(|n| (n.id.clone(), n.position)).collect();
        let place_fn = |list: &[FlowNode], id: &str| -> Option<Point> {
            list.iter()
                .find(|n| n.id == id)
                .or_else(|| {
                    let g = id.strip_prefix("group:")?;
                    list.iter().find(|n| n.data.group.as_deref() == Some(g))
                })
                .map(|n| n.position)
        };
        let anchor = toggled
            .as_ref()
            .and_then(|id| Some((place_fn(&old, id)?, place_fn(&target, id)?)));
        let Some((anchor_from, anchor_to)) = anchor else {
            nodes.set(target);
            edges.set(new_edges);
            return;
        };

        let target_ids: HashSet<String> = target.iter().map(|n| n.id.clone()).collect();
        let mut frames: Vec<(FlowNode, Point, Point)> = target
            .iter()
            .map(|n| {
                (
                    n.clone(),
                    old_pos.get(&n.id).copied().unwrap_or(anchor_from),
                    n.position,
                )
            })
            .collect();
        frames.extend(
            old.iter()
                .filter(|n| !target_ids.contains(&n.id))
                .map(|n| (n.clone(), n.position, anchor_to)),
        );
        let old_ids: HashSet<String> = old.iter().map(|n| n.id.clone()).collect();
        let arriving: HashSet<String> = target_ids.difference(&old_ids).cloned().collect();
        let leaving: HashSet<String> = old_ids.difference(&target_ids).cloned().collect();
        let mut moving_edges = new_edges.clone();
        for e in edges.peek().iter() {
            if (leaving.contains(&e.source) || leaving.contains(&e.target))
                && !moving_edges
                    .iter()
                    .any(|m| m.id == e.id && m.source == e.source && m.target == e.target)
            {
                let mut e = e.clone();
                e.id = format!("{}-out", e.id);
                moving_edges.push(e);
            }
        }
        anim += 1;
        let me = *anim.peek();
        spawn(async move {
            const STEPS: u32 = 12;
            for i in 1..=STEPS {
                if *anim.peek() != me {
                    return;
                }
                let t = i as f64 / STEPS as f64;
                let e = 1.0 - (1.0 - t).powi(3);
                let fade = |id: &str| {
                    if arriving.contains(id) {
                        t
                    } else if leaving.contains(id) {
                        1.0 - t
                    } else {
                        1.0
                    }
                };
                nodes.set(
                    frames
                        .iter()
                        .map(|(n, a, b)| {
                            let mut n = n.clone();
                            n.position =
                                Point::new(a.x + (b.x - a.x) * e, a.y + (b.y - a.y) * e);
                            n.data.opacity = fade(&n.id);
                            n
                        })
                        .collect(),
                );
                edges.set(
                    moving_edges
                        .iter()
                        .map(|ed| {
                            let o = fade(&ed.source).min(fade(&ed.target));
                            let mut ed = ed.clone();
                            if o < 1.0 {
                                ed.style = Some(format!(
                                    "{} opacity: {o};",
                                    ed.style.clone().unwrap_or_default()
                                ));
                            }
                            ed
                        })
                        .collect(),
                );
                api::sleep_ms(16).await;
            }
            if *anim.peek() == me {
                nodes.set(target);
                edges.set(new_edges);
            }
        });
    });

    let mut relayout = move || {
        let Some(mut m) = map.peek().clone() else { return };
        m.across = across.peek().clone();
        let laid = compute_positions(&nodes.peek(), &m);
        nodes.with_mut(|ns| {
            for n in ns.iter_mut() {
                if let Some(p) = laid.get(&n.id) {
                    n.position = *p;
                }
            }
        });
        flow.fit_view(250);
    };

    let press = use_context::<ToolPress>().0;
    let mut seen_press = use_signal(|| press.peek().0);
    use_effect(move || {
        let (n, tool) = *press.read();
        if n == *seen_press.peek() {
            return;
        }
        seen_press.set(n);
        match tool {
            Tool::Fit => flow.fit_view(250),
            Tool::Relayout => relayout(),
            Tool::None => {}
        }
    });

    use_effect(move || {
        let a = map.read().as_ref().map(|m| About {
            title: m
                .title
                .clone()
                .unwrap_or_else(|| chosen.peek().clone().unwrap_or_default()),
            note: m.note.clone(),
        });
        if *about.peek() != a {
            about.set(a);
        }
    });

    use_effect(move || {
        let sel = selected.read().clone();
        if *placed.read() && place.peek().selected != sel {
            place.with_mut(|p| p.selected = sel);
        }
    });

    let current = map.read().clone();

    rsx! {
        div { class: "mdb",
            if !trail.read().is_empty() {
                nav { class: "mdb-crumbs mdb-crumbs-bar",
                    for (i, t) in trail.read().clone().into_iter().enumerate() {
                        button {
                            key: "{i}",
                            class: "mdb-crumb",
                            onclick: move |_| {
                                let back = trail.peek()[i].clone();
                                trail.with_mut(|v| v.truncate(i));
                                chosen.set(Some(back));
                            },
                            "{t.trim_end_matches(\".json\")}"
                        }
                        span { class: "mdb-crumb-sep", "›" }
                    }
                    span { class: "mdb-crumb-here", {current.as_ref().and_then(|m| m.title.clone()).unwrap_or_default()} }
                }
            }
            if let Some(err) = error.read().clone() {
                if gone_map.read().is_some() {
                    div { class: "mdb-banner mdb-warn", role: "status", "{err}" }
                } else {
                    div { class: "mdb-banner mdb-error", role: "alert",
                        strong { "Map error: " }
                        code { "{err}" }
                    }
                }
            }
            if !warnings.read().is_empty() {
                div { class: "mdb-banner mdb-warn",
                    for w in warnings.read().iter() {
                        div { "{w}" }
                    }
                }
            }
            div { class: "mdb-body",
                div { class: "mdb-canvas", style: "{FLOW_DARK_THEME_STYLE}",
                    Flow {
                        nodes,
                        edges,
                        handle: flow,
                        fit_view: false,
                        min_zoom: 0.02,
                        max_zoom: 3.0,
                        pan_on_scroll: false,
                        delete_key: false,
                        on_connect: move |_| {},
                        on_node_click: move |id: String| selected.set(Some(id)),
                        on_pane_click: move |_| selected.set(None),
                        node_view: move |ctx: NodeViewCtx<NodeData>| rsx! { MapNodeView { ctx } },
                        edge_view: move |ctx: EdgeViewCtx| rsx! { MapEdgeView { ctx } },
                        Background {}
                        KeepView { place, placed }
                        Groups { nodes, map }
                        SeqHandles { nodes }
                        Controls {}
                        if let Some(m) = current.as_ref() {
                            Legend { map: m.clone() }
                        }
                        if dock_open() { DetailInset {} }
                        if let (Some(m), false) = (current.as_ref(), dock_open()) {
                            button {
                                class: "mdb-detail-tab",
                                title: "expand the detail panel",
                                onpointerdown: move |e| e.stop_propagation(),
                                onclick: move |_| { dock_open.set(true); save_dock(true); },
                                span { "‹" }
                                span { class: "mdb-detail-tab-text",
                                    "detail"
                                    if let Some(l) = selected.read().as_ref().and_then(|id| m.nodes.iter().find(|n| &n.id == id)).map(|n| n.label().to_string()) { " · {l}" }
                                }
                            }
                        }
                        if let (None, Some(_), true) = (selected.read().clone(), current.as_ref(), dock_open()) {
                            aside {
                                class: "mdb-detail",
                                onpointerdown: move |e| e.stop_propagation(),
                                onwheel: move |e| e.stop_propagation(),
                                div { class: "mdb-detail-head",
                                    h2 { class: "mdb-detail-none", "detail" }
                                    button {
                                        class: "mdb-btn mdb-close",
                                        aria_label: "collapse",
                                        title: "collapse the detail panel",
                                        onclick: move |_| { dock_open.set(false); save_dock(false); },
                                        "›"
                                    }
                                }
                                p { class: "mdb-empty", "select a node, or a row, column, or cell in a table: its detail shows here" }
                            }
                        }
                        if let (Some(id), Some(m), true) = (selected.read().clone(), current.as_ref(), dock_open()) {
                            Detail {
                                map: m.clone(),
                                id,
                                on_hide: move |_| { dock_open.set(false); save_dock(false); },
                                on_open: move |target: String| {
                                    if let Some(here) = chosen.peek().clone() {
                                        trail.with_mut(|v| v.push(here));
                                    }
                                    chosen.set(Some(target));
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn KeepView(place: Signal<ViewPlace>, placed: Signal<bool>) -> Element {
    let core = use_context::<FlowCore>();
    let mut place = place;
    use_effect(move || {
        let v = *core.viewport.read();
        let now = Some((v.x, v.y, v.zoom));
        if *placed.read() && place.peek().viewport != now {
            place.with_mut(|p| p.viewport = now);
        }
    });
    rsx! {}
}

fn col_runs(cols: &[model::TableHead]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for c in cols {
        let g = c.group.clone().unwrap_or_default();
        match out.last_mut() {
            Some((last, n)) if *last == g => *n += 1,
            _ => out.push((g, 1)),
        }
    }
    out
}

fn chain(table: &model::Table, r0: usize, c0: usize) -> Vec<Hop> {
    let cell = |r: usize, c: usize| {
        table
            .rows
            .get(r)
            .and_then(|x| x.cells.get(c))
            .and_then(|x| x.as_ref())
    };
    let is_write = |a: &str| matches!(a, "writes" | "reads-writes" | "creates");
    let is_read = |a: &str| matches!(a, "reads" | "reads-writes");
    let once = |r: usize, c: usize| cell(r, c).is_some_and(|x| x.note.contains(", once"));
    let device = |r: usize| table.rows.get(r).is_some_and(|x| x.kind == "device");
    let types = |r: usize| table.rows.get(r).map(|x| x.types.clone()).unwrap_or_default();
    let meet = |a: &[String], b: &[String]| -> Option<Vec<String>> {
        if a.is_empty() {
            return Some(b.to_vec());
        }
        if b.is_empty() {
            return Some(a.to_vec());
        }
        let both: Vec<String> = a.iter().filter(|x| b.contains(x)).cloned().collect();
        (!both.is_empty()).then_some(both)
    };
    let Some(start) = cell(r0, c0) else {
        return Vec::new();
    };
    let down = is_write(&start.access);
    let mut hops = vec![Hop {
        step: 1,
        row: r0,
        col: c0,
        end: false,
        fields: start.fields.clone(),
    }];
    let mut seen: HashSet<(usize, usize)> = HashSet::from([(r0, c0)]);
    let mut frontier: Vec<(usize, usize, Vec<String>)> = vec![(r0, c0, start.fields.clone())];
    let mut step = 1;
    while !frontier.is_empty() {
        step += 1;
        let mut next = Vec::new();
        for (r, c, fields) in frontier {
            if device(r) && (r, c) != (r0, c0) {
                continue;
            }
            for k in 0..table.columns.len() {
                if k == c || once(r, k) || seen.contains(&(r, k)) {
                    continue;
                }
                let Some(x) = cell(r, k) else { continue };
                if !(if down {
                    is_read(&x.access)
                } else {
                    is_write(&x.access)
                }) {
                    continue;
                }
                let Some(carried) = meet(&fields, &x.fields) else {
                    continue;
                };
                seen.insert((r, k));
                let flow = &table.columns[k].flow;
                let tys = types(r);
                let mut onward: Vec<(usize, Vec<String>)> = Vec::new();
                for rr in 0..table.rows.len() {
                    if rr == r || seen.contains(&(rr, k)) || once(rr, k) {
                        continue;
                    }
                    let Some(y) = cell(rr, k) else { continue };
                    if !(if down {
                        is_write(&y.access)
                    } else {
                        is_read(&y.access)
                    }) {
                        continue;
                    }
                    if flow.is_empty() {
                        onward.push((rr, y.fields.clone()));
                        continue;
                    }
                    let tys2 = types(rr);
                    let matches_in = |t: &String, f: &String| {
                        tys.contains(t) && (carried.is_empty() || f.is_empty() || carried.contains(f))
                    };
                    let fs: Vec<String> = if down {
                        flow.iter()
                            .filter(|e| {
                                tys2.contains(&e.out.0)
                                    && e.from.iter().any(|(t, f)| matches_in(t, f))
                            })
                            .map(|e| e.out.1.clone())
                            .collect()
                    } else {
                        flow.iter()
                            .filter(|e| {
                                tys.contains(&e.out.0)
                                    && (carried.is_empty()
                                        || e.out.1.is_empty()
                                        || carried.contains(&e.out.1))
                            })
                            .flat_map(|e| {
                                e.from
                                    .iter()
                                    .filter(|(t, _)| tys2.contains(t))
                                    .map(|(_, f)| f.clone())
                                    .collect::<Vec<_>>()
                            })
                            .collect()
                    };
                    if !fs.is_empty() {
                        let mut fs = fs;
                        fs.sort();
                        fs.dedup();
                        onward.push((
                            rr,
                            if fs.iter().any(|f| f.is_empty()) {
                                Vec::new()
                            } else {
                                fs
                            },
                        ));
                    }
                }
                hops.push(Hop {
                    step,
                    row: r,
                    col: k,
                    end: onward.is_empty(),
                    fields: carried,
                });
                for (rr, fs) in onward {
                    seen.insert((rr, k));
                    hops.push(Hop {
                        step: step + 1,
                        row: rr,
                        col: k,
                        end: device(rr),
                        fields: fs.clone(),
                    });
                    if !device(rr) {
                        next.push((rr, k, fs));
                    }
                }
            }
        }
        if !next.is_empty() {
            step += 1;
        }
        frontier = next;
    }
    hops
}

fn pick_detail(table: &model::Table, p: Pick) -> (String, Vec<(String, String)>) {
    let who = |c: usize| {
        table
            .columns
            .get(c)
            .map(|h| {
                format!(
                    "{}{}",
                    h.group
                        .as_ref()
                        .map(|g| format!("{g} · "))
                        .unwrap_or_default(),
                    h.label
                )
            })
            .unwrap_or_default()
    };
    let what = |r: usize| table.rows.get(r).map(|x| x.label.clone()).unwrap_or_default();
    let owner_of = |r: usize| {
        (0..r)
            .rev()
            .find_map(|i| table.rows.get(i).filter(|x| x.subsection).map(|x| x.label.clone()))
            .unwrap_or_default()
    };
    let about = |v: &str| {
        let cut = v
            .find(" (")
            .into_iter()
            .chain(v.find(". "))
            .min()
            .unwrap_or(v.len());
        v[..cut].chars().take(200).collect::<String>()
    };
    let lines = |xs: Vec<(&str, String)>| {
        xs.into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Vec<_>>()
    };
    match p {
        Pick::Row(r) => {
            let row = &table.rows[r];
            let by = |acc: &[&str]| {
                row.cells
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        c.as_ref()
                            .filter(|c| acc.contains(&c.access.as_str()))
                            .map(|_| who(i))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            (
                format!("{} · {}", owner_of(r), row.label),
                lines(vec![
                    ("data", about(&row.note)),
                    ("created by", by(&["creates"])),
                    ("declared by (D)", by(&["declares"])),
                    ("produced by (W)", by(&["writes", "reads-writes"])),
                    ("consumed by (R)", by(&["reads", "reads-writes"])),
                    ("question", row.flag.clone().unwrap_or_default()),
                ]),
            )
        }
        Pick::Col(c) => {
            let on = |acc: &[&str]| {
                table
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(r, row)| {
                        row.cells
                            .get(c)
                            .and_then(|x| x.as_ref())
                            .filter(|x| acc.contains(&x.access.as_str()))
                            .map(|_| format!("{} · {}", owner_of(r), what(r)))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            (
                who(c),
                lines(vec![
                    ("system", about(&table.columns[c].note)),
                    ("creates", on(&["creates"])),
                    ("declares (D)", on(&["declares"])),
                    ("writes (W)", on(&["writes", "reads-writes"])),
                    ("reads (R)", on(&["reads", "reads-writes"])),
                    ("question", table.columns[c].flag.clone().unwrap_or_default()),
                ]),
            )
        }
        Pick::Cell(r, c) => {
            let note = table
                .rows
                .get(r)
                .and_then(|row| row.cells.get(c))
                .and_then(|x| x.clone())
                .map(|x| x.note)
                .unwrap_or_default();
            let mut out = vec![(
                "how and when",
                note.split_once(": ")
                    .map(|x| x.1.to_string())
                    .unwrap_or(note),
            )];
            let hops = chain(table, r, c);
            let down = table
                .rows
                .get(r)
                .and_then(|x| x.cells.get(c))
                .and_then(|x| x.as_ref())
                .is_some_and(|x| !matches!(x.access.as_str(), "reads" | "declares"));
            let circled = |n: usize| {
                ["①", "②", "③", "④", "⑤", "⑥", "⑦", "⑧", "⑨", "⑩", "⑪", "⑫"]
                    .get(n - 1)
                    .map(|x| x.to_string())
                    .unwrap_or_else(|| format!("({n})"))
            };
            let when = |r: usize, c: usize| {
                table
                    .rows
                    .get(r)
                    .and_then(|x| x.cells.get(c))
                    .and_then(|x| x.as_ref())
                    .map(|x| {
                        x.note
                            .rsplit(" · ")
                            .next()
                            .unwrap_or("")
                            .split(" | ")
                            .next()
                            .unwrap_or("")
                            .to_string()
                    })
                    .unwrap_or_default()
            };
            let word = |r: usize, c: usize| {
                table
                    .rows
                    .get(r)
                    .and_then(|x| x.cells.get(c))
                    .and_then(|x| x.as_ref())
                    .map(|x| match x.access.as_str() {
                        "creates" => "creates",
                        "declares" => "declares",
                        "writes" => "writes",
                        "reads-writes" => "reads + writes",
                        _ => "reads",
                    })
                    .unwrap_or("")
            };
            let mut steps: Vec<String> = Vec::new();
            let mut groups: Vec<((usize, usize, &str, String), Vec<String>)> = Vec::new();
            for h in hops.iter().skip(1) {
                let key = (h.step, h.col, word(h.row, h.col), when(h.row, h.col));
                let item = format!(
                    "{} · {}{}{}",
                    owner_of(h.row),
                    what(h.row),
                    if h.fields.is_empty() {
                        String::new()
                    } else {
                        format!(" (.{})", h.fields.join(", ."))
                    },
                    if h.end { " (end)" } else { "" }
                );
                match groups.iter_mut().find(|g| g.0 == key) {
                    Some(g) => g.1.push(item),
                    None => groups.push((key, vec![item])),
                }
            }
            groups.sort_by_key(|g| g.0.0);
            for ((step, col, w, wh), items) in groups {
                steps.push(format!(
                    "{} {} {} {} · {}",
                    circled(step),
                    who(col),
                    w,
                    items.join(", "),
                    wh
                ));
            }
            if !steps.is_empty() {
                out.push((
                    if down {
                        "then, in order"
                    } else {
                        "before it, in order"
                    },
                    steps.join("\n"),
                ));
            }
            (
                format!("{} {} {} · {}", who(c), word(r, c), owner_of(r), what(r)),
                lines(out),
            )
        }
    }
}

#[component]
fn TableView(table: model::Table, id: String) -> Element {
    let ncols = table.columns.len();
    let picks = use_context::<TablePicks>().0;
    let key = id.clone();
    let picked_now = picks.read().get(&key).copied();
    #[derive(Clone)]
    struct Picked {
        picks: Signal<HashMap<String, Pick>>,
        key: String,
        now: Option<Pick>,
    }
    impl Picked {
        fn read(&self) -> Option<Pick> {
            self.now
        }
        fn peek(&self) -> Option<Pick> {
            self.picks.peek().get(&self.key).copied()
        }
        fn set(&mut self, p: Option<Pick>) {
            let k = self.key.clone();
            self.picks.with_mut(|m| match p {
                Some(p) => {
                    m.insert(k, p);
                }
                None => {
                    m.remove(&k);
                }
            });
        }
    }
    let picked = Picked {
        picks,
        key,
        now: picked_now,
    };
    let mut selected = use_context::<Selected>().0;
    let node_id = id.clone();
    let mut hover = use_signal(|| None::<(Option<usize>, Option<usize>)>);
    let touches_row = |r: usize| -> Vec<usize> {
        table
            .rows
            .get(r)
            .map(|row| {
                row.cells
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.is_some())
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default()
    };
    let touches_col = |c: usize| -> Vec<usize> {
        table
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.cells.get(c).is_some_and(|x| x.is_some()))
            .map(|(i, _)| i)
            .collect()
    };
    let hops: HashMap<(usize, usize), Hop> = match picked.read() {
        Some(Pick::Cell(r, c)) => chain(&table, r, c)
            .into_iter()
            .map(|h| ((h.row, h.col), h))
            .collect(),
        _ => HashMap::new(),
    };
    let (lit_rows, lit_cols): (HashSet<usize>, HashSet<usize>) = match picked.read() {
        Some(Pick::Row(r)) => (HashSet::from([r]), touches_row(r).into_iter().collect()),
        Some(Pick::Col(c)) => (touches_col(c).into_iter().collect(), HashSet::from([c])),
        Some(Pick::Cell(_, _)) => (
            hops.keys().map(|k| k.0).collect(),
            hops.keys().map(|k| k.1).collect(),
        ),
        None => (HashSet::new(), HashSet::new()),
    };
    let (hover_r, hover_c) = hover.read().unwrap_or((None, None));
    let any = picked.read().is_some();
    let row_class = |r: usize, base: &str| {
        let mut k = base.to_string();
        if lit_rows.contains(&r) {
            k.push_str(" is-lit");
        } else if any {
            k.push_str(" is-dim");
        }
        if hover_r == Some(r) {
            k.push_str(" is-hover");
        }
        k
    };
    let col_lit = |c: usize| lit_cols.contains(&c);
    let desk_cols = use_context::<DeskLit>()
        .0
        .read()
        .as_ref()
        .map(|l| l.columns.clone());
    let desk_off = |c: usize| desk_cols.as_ref().is_some_and(|k| !k.contains(&c));

    rsx! {
        if !table.legend.is_empty() {
            div { class: "mdb-sheet-legend",
                for (i, l) in table.legend.iter().enumerate() {
                    div { key: "{i}", class: "mdb-sheet-legend-item",
                        if !l.short.is_empty() {
                            span { class: "mdb-sheet-cell mdb-sheet-{l.access} mdb-sheet-key", "{l.short}" }
                        } else if !l.access.is_empty() {
                            span { class: "mdb-sheet-flag", "{l.access}" }
                        }
                        span { "{l.text}" }
                    }
                }
            }
        }
        table { class: "mdb-sheet", onmouseleave: move |_| hover.set(None),
            thead {
                if table.columns.iter().any(|c| c.group.is_some()) {
                    tr {
                        th { class: "mdb-sheet-corner mdb-sheet-corner-top" }
                        for (i, (g, n)) in col_runs(&table.columns).into_iter().enumerate() {
                            th { key: "{i}", class: "mdb-sheet-group", colspan: "{n}", "{g}" }
                        }
                    }
                }
                tr {
                    th { class: "mdb-sheet-corner", "{table.corner}" }
                    for (i, c) in table.columns.iter().enumerate() {
                        th {
                            key: "{i}",
                            class: format!(
                                "mdb-sheet-col{}{}{}{}",
                                if col_lit(i) { " is-lit" } else if any { " is-dim" } else { "" },
                                if hover_c == Some(i) { " is-hover" } else { "" },
                                if picked.read() == Some(Pick::Col(i)) { " is-picked" } else { "" },
                                if desk_off(i) { " is-desk-off" } else if desk_cols.is_some() { " is-desk-on" } else { "" }
                            ),
                            title: "{c.note}",
                            style: "--k: {kind_color(Some(&c.kind))};",
                            onmouseenter: move |_| hover.set(Some((None, Some(i)))),
                            onclick: {
                                let mut picked = picked.clone();
                                let node_id = node_id.clone();
                                move |e: Event<MouseData>| {
                                    e.stop_propagation();
                                    let p = Pick::Col(i);
                                    let now = picked.peek();
                                    picked.set(if now == Some(p) { None } else { Some(p) });
                                    selected.set(Some(node_id.clone()));
                                }
                            },
                            div { class: "mdb-sheet-coltext",
                                "{c.label}"
                                if let Some(f) = c.flag.as_deref() {
                                    span { class: "mdb-sheet-flag", " · {f}" }
                                }
                            }
                        }
                    }
                }
            }
            tbody {
                for (r, row) in table.rows.iter().enumerate() {
                    if row.section {
                        tr { key: "{r}", class: "mdb-sheet-section", th { colspan: "{ncols + 1}", "{row.label}" } }
                    } else if row.subsection {
                        tr { key: "{r}", class: "mdb-sheet-subsection", th { colspan: "{ncols + 1}", "{row.label}" } }
                    } else {
                        tr { key: "{r}", class: row_class(r, "mdb-sheet-tr"),
                            th {
                                class: format!("mdb-sheet-row{}", if picked.read() == Some(Pick::Row(r)) { " is-picked" } else { "" }),
                                title: "{row.note}",
                                style: "--k: {kind_color(Some(&row.kind))};",
                                onmouseenter: move |_| hover.set(Some((Some(r), None))),
                                onclick: {
                                    let mut picked = picked.clone();
                                    let node_id = node_id.clone();
                                    move |e: Event<MouseData>| {
                                        e.stop_propagation();
                                        let p = Pick::Row(r);
                                        let now = picked.peek();
                                        picked.set(if now == Some(p) { None } else { Some(p) });
                                        selected.set(Some(node_id.clone()));
                                    }
                                },
                                "{row.label}"
                                if let Some(f) = row.flag.as_deref() {
                                    span { class: "mdb-sheet-flag", " · {f}" }
                                }
                            }
                            for (i, cell) in row.cells.iter().enumerate() {
                                td {
                                    key: "{i}",
                                    class: format!(
                                        "{}{}{}",
                                        if col_lit(i) { "is-lit-col" } else { "" },
                                        if hover_c == Some(i) || (hover_r == Some(r) && hover_c.is_none()) { " is-hover" } else { "" },
                                        if desk_off(i) { " is-desk-off" } else { "" }
                                    ),
                                    onmouseenter: move |_| hover.set(Some((Some(r), Some(i)))),
                                    onclick: {
                                        let mut picked = picked.clone();
                                        let empty = cell.is_none();
                                        move |e: Event<MouseData>| {
                                            if empty {
                                                e.stop_propagation();
                                                picked.set(None);
                                            }
                                        }
                                    },
                                    if let Some(c) = cell {
                                        if let Some(h) = hops.get(&(r, i)) {
                                            span { class: if h.end { "mdb-sheet-step is-end" } else { "mdb-sheet-step" }, "{h.step}" }
                                        }
                                        div {
                                            class: format!(
                                                "mdb-sheet-cell mdb-sheet-{}{}{}",
                                                c.access,
                                                if picked.read() == Some(Pick::Cell(r, i)) { " is-picked" } else { "" },
                                                if !hops.is_empty() && !hops.contains_key(&(r, i)) {
                                                    " is-off"
                                                } else if hops.contains_key(&(r, i)) {
                                                    " is-chain"
                                                } else {
                                                    ""
                                                }
                                            ),
                                            title: "{c.note}",
                                            onclick: {
                                                let mut picked = picked.clone();
                                                let node_id = node_id.clone();
                                                move |e: Event<MouseData>| {
                                                    e.stop_propagation();
                                                    let p = Pick::Cell(r, i);
                                                    let now = picked.peek();
                                                    picked.set(if now == Some(p) { None } else { Some(p) });
                                                    selected.set(Some(node_id.clone()));
                                                }
                                            },
                                            "{c.short}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MapNodeView(ctx: NodeViewCtx<NodeData>) -> Element {
    let node = &ctx.node;
    let linked = use_context::<Linked>().0;
    let traced = use_context::<Traced>().0;
    let state = if node.selected {
        " mdb-selected"
    } else if traced.read().0.contains(&node.id) {
        " mdb-producer"
    } else if traced.read().1.contains(&node.id) {
        " mdb-consumer"
    } else if linked.read().contains(&node.id) {
        " mdb-linked"
    } else {
        ""
    };
    let api = match node.data.kind.as_deref() {
        Some("API") => " mdb-api",
        Some("crate") => " mdb-crate-node",
        _ => "",
    };
    let dim = if node.data.dim { " mdb-dim" } else { "" };
    let desk = match use_context::<DeskLit>().0.read().as_ref() {
        Some(_) if node.data.table.is_some() => "",
        Some(l) if l.nodes.contains(&node.id) => " mdb-desk-on",
        Some(_) => " mdb-desk-off",
        None => "",
    };
    let has_fold = node.data.runs > 0 || (node.data.group_node && node.data.group.is_none());
    let has_kind = node.data.kind.is_some();
    let fold_cls = if has_fold { " mdb-has-fold" } else { "" };
    let kind_cls = if has_kind { " mdb-has-kind" } else { "" };
    let class = format!("mdb-node{api}{dim}{desk}{state}{fold_cls}{kind_cls}");
    let mut collapsed = use_context::<Folded>().0;
    let id = node.id.clone();
    let folded = node.data.hidden > 0 || collapsed.read().contains(&id);
    let width_style = node
        .data
        .width
        .map(|w| format!("width: {w}px; box-sizing: border-box;"))
        .unwrap_or_default();
    if let Some(t) = node.data.table.clone() {
        return rsx! {
            div { class: "{class} mdb-table-node mdb-is-table", style: "--k: {node.data.color}; opacity: {node.data.opacity};",
                div { class: "mdb-label", "{node.label}" }
                TableView { table: t, id: node.id.clone() }
            }
        };
    }
    rsx! {
        div { class, style: "--k: {node.data.color}; {width_style} opacity: {node.data.opacity};",
            div { class: "mdb-label",
                "{node.label}"
                if node.data.hidden > 0 && !node.label.split_whitespace().any(|w| w == node.data.hidden.to_string()) {
                    span { class: "mdb-hidden", " +{node.data.hidden}" }
                }
            }
            if let Some(kind) = node.data.kind.as_deref() {
                div { class: "mdb-kind", "{kind}"
                    if node.data.opens {
                        span { class: "mdb-opens", " · opens ↳" }
                    }
                    if node.data.spawned {
                        span { class: "mdb-opens", " · initialized" }
                    }
                    if let Some(c) = node.data.krate.as_deref() {
                        span { class: "mdb-crate", "{c}" }
                    }
                    if let Some(b) = node.data.badge.as_deref() {
                        span { class: "mdb-badge", " · {b}" }
                    }
                }
            }
            if has_fold {
                button {
                    class: "mdb-fold",
                    title: if folded { "expand" } else { "collapse" },
                    onpointerdown: move |evt| evt.stop_propagation(),
                    onclick: move |evt| {
                        evt.stop_propagation();
                        let id = id.clone();
                        collapsed.with_mut(|c| {
                            if !c.remove(&id) {
                                c.insert(id);
                            }
                        });
                    },
                    if folded { "+" } else { "-" }
                }
            }
        }
    }
}

#[component]
fn Groups(nodes: Signal<Vec<FlowNode>>, map: Signal<Option<MapFile>>) -> Element {
    let core = use_context::<FlowCore>();
    let mut collapsed = use_context::<Folded>().0;
    let mut across = use_context::<Across>().0;
    let current = use_context::<CurrentMap>().0;
    let turnable = use_context::<Turnable>().0;
    let mut drag = use_signal(|| None::<(String, f64, f64)>);

    let worlds = use_memo(move || {
        let m = map.read();
        let Some(m) = m.as_ref() else {
            return Vec::<(String, String, HashSet<String>)>::new();
        };
        m.worlds
            .iter()
            .map(|root| {
                let mut members: HashSet<String> = HashSet::from([root.clone()]);
                let mut stack = vec![root.clone()];
                while let Some(v) = stack.pop() {
                    for e in m
                        .edges
                        .iter()
                        .filter(|e| e.from == v && !is_relation(e.kind.as_deref()))
                    {
                        if members.insert(e.to.clone()) {
                            stack.push(e.to.clone());
                        }
                    }
                }
                let label = m
                    .nodes
                    .iter()
                    .find(|n| &n.id == root)
                    .map(|n| n.label().to_string())
                    .unwrap_or_else(|| root.clone());
                let folded: Vec<String> = m
                    .nodes
                    .iter()
                    .filter(|n| members.contains(&n.id))
                    .filter_map(|n| n.group.clone())
                    .map(|g| format!("group:{g}"))
                    .collect();
                members.extend(folded);
                (root.clone(), label, members)
            })
            .collect()
    });

    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, closure::Closure};
        let listeners = use_hook(move || {
            let on_move = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(
                move |e: web_sys::PointerEvent| {
                    let Some((name, lx, ly)) = drag.peek().clone() else {
                        return;
                    };
                    let (x, y) = (e.client_x() as f64, e.client_y() as f64);
                    let zoom = core.viewport.peek().zoom.max(0.01);
                    let (dx, dy) = ((x - lx) / zoom, (y - ly) / zoom);
                    let world = name
                        .strip_prefix("world:")
                        .and_then(|r| {
                            worlds
                                .peek()
                                .iter()
                                .find(|w| w.0 == r)
                                .map(|w| w.2.clone())
                        })
                        .or_else(|| {
                            name.strip_prefix("wgroup:").map(|g| {
                                let roots: Vec<String> = map
                                    .peek()
                                    .as_ref()
                                    .and_then(|m| {
                                        m.world_groups
                                            .iter()
                                            .find(|x| x.label == g)
                                            .map(|x| x.roots.clone())
                                    })
                                    .unwrap_or_default();
                                worlds
                                    .peek()
                                    .iter()
                                    .filter(|w| roots.contains(&w.0))
                                    .flat_map(|w| w.2.iter().cloned())
                                    .collect::<HashSet<String>>()
                            })
                        });
                    nodes.with_mut(|v| {
                        for n in v.iter_mut() {
                            let moves = match &world {
                                Some(members) => members.contains(&n.id),
                                None => n.data.group.as_deref() == Some(name.as_str()),
                            };
                            if moves {
                                n.position = Point::new(n.position.x + dx, n.position.y + dy);
                            }
                        }
                    });
                    drag.set(Some((name, x, y)));
                },
            );
            let on_up = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |_| {
                if drag.peek().is_some() {
                    drag.set(None);
                }
            });
            if let Some(w) = web_sys::window() {
                let _ = w.add_event_listener_with_callback(
                    "pointermove",
                    on_move.as_ref().unchecked_ref(),
                );
                let _ = w.add_event_listener_with_callback(
                    "pointerup",
                    on_up.as_ref().unchecked_ref(),
                );
            }
            std::rc::Rc::new((on_move, on_up))
        });
        use_drop(move || {
            if let Some(w) = web_sys::window() {
                let _ = w.remove_event_listener_with_callback(
                    "pointermove",
                    listeners.0.as_ref().unchecked_ref(),
                );
                let _ = w.remove_event_listener_with_callback(
                    "pointerup",
                    listeners.1.as_ref().unchecked_ref(),
                );
            }
        });
    }

    let mut boxes: Vec<(String, Rect)> = Vec::new();
    for n in nodes.read().iter() {
        let Some(g) = n.data.group.as_ref() else { continue };
        let r = Rect::from_points(n.position, size_of(n));
        match boxes.iter_mut().find(|(name, _)| name == g) {
            Some((_, b)) => *b = b.union(&r),
            None => boxes.push((g.clone(), r)),
        }
    }
    let grips = boxes.clone();
    let world_boxes: Vec<(String, String, Rect)> = worlds
        .read()
        .iter()
        .filter_map(|(root, label, members)| {
            nodes
                .read()
                .iter()
                .filter(|n| members.contains(&n.id))
                .map(|n| Rect::from_points(n.position, size_of(n)))
                .reduce(|a, b| a.union(&b))
                .map(|r| (root.clone(), label.clone(), r))
        })
        .collect();
    let title_px = 24.0 / core.viewport.read().zoom.max(0.01);
    let group_boxes: Vec<(String, Rect)> = map
        .read()
        .as_ref()
        .map(|m| {
            m.world_groups
                .iter()
                .filter_map(|g| {
                    world_boxes
                        .iter()
                        .filter(|w| g.roots.contains(&w.0))
                        .map(|w| w.2)
                        .reduce(|a, b| a.union(&b))
                        .map(|r| (g.label.clone(), r))
                })
                .collect()
        })
        .unwrap_or_default();

    rsx! {
        WorldLayer { class: "mdb-groups",
            for (label, r) in group_boxes.clone() {
                div {
                    key: "wgroup:{label}",
                    class: "mdb-world-group",
                    style: "left:{r.x - 76.0}px;top:{r.y - 146.0}px;width:{r.width + 152.0}px;height:{r.height + 186.0}px;",
                }
            }
            for (root, _label, r) in world_boxes.clone() {
                div {
                    key: "world:{root}",
                    class: "mdb-world",
                    style: "left:{r.x - 40.0}px;top:{r.y - 74.0}px;width:{r.width + 80.0}px;height:{r.height + 110.0}px;",
                }
            }
            for (name, r) in boxes {
                div {
                    key: "{name}",
                    class: "mdb-group",
                    style: "left:{r.x - 14.0}px;top:{r.y - 30.0}px;width:{r.width + 28.0}px;height:{r.height + 44.0}px;",
                }
            }
        }
        // Grips carry `df-node` so dioxus-flow's built-in `.df-world-layer` / `.df-node`
        // hit-testing makes them draggable cleanly inside the flow canvas.
        WorldLayer { class: "mdb-group-grips",
            for (label, r, room) in group_boxes.iter().map(|(l, r)| {
                let next = group_boxes
                    .iter()
                    .filter(|(_, o)| o.x > r.x + 1.0 && o.y < r.y + r.height && o.y + o.height > r.y)
                    .map(|(_, o)| o.x)
                    .fold(f64::INFINITY, f64::min);
                (
                    l.clone(),
                    *r,
                    if next.is_finite() {
                        format!("max-width:{}px;", next - r.x - 12.0)
                    } else {
                        String::new()
                    },
                )
            }).collect::<Vec<_>>() {
                div {
                    key: "wgroup:{label}",
                    class: if drag.read().as_ref().is_some_and(|d| d.0 == format!("wgroup:{label}")) { "df-node mdb-wgroup-grip mdb-dragging" } else { "df-node mdb-wgroup-grip" },
                    style: "left:{r.x - 76.0}px;top:{r.y - 146.0}px;font-size:{title_px}px;{room}",
                    title: "{label}: drag to move",
                    onpointerdown: {
                        let key = format!("wgroup:{label}");
                        move |evt: Event<PointerData>| {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let p = evt.client_coordinates();
                            drag.set(Some((key.clone(), p.x, p.y)));
                        }
                    },
                    "{label}"
                }
            }
            for (root, label, r) in world_boxes {
                div {
                    key: "world:{root}",
                    class: if drag.read().as_ref().is_some_and(|d| d.0 == format!("world:{root}")) { "df-node mdb-world-grip mdb-dragging" } else { "df-node mdb-world-grip" },
                    style: "left:{r.x - 40.0}px;top:{r.y - 74.0}px;",
                    title: "drag to move the whole world",
                    onpointerdown: {
                        let key = format!("world:{root}");
                        move |evt: Event<PointerData>| {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let p = evt.client_coordinates();
                            drag.set(Some((key.clone(), p.x, p.y)));
                        }
                    },
                    "{label}"
                }
            }
            for (name, r) in grips {
                div {
                    key: "{name}",
                    class: if drag.read().as_ref().is_some_and(|d| d.0 == name) { "df-node mdb-group-grip mdb-dragging" } else { "df-node mdb-group-grip" },
                    style: "left:{r.x - 14.0}px;top:{r.y - 30.0}px;",
                    title: "drag to move the group",
                    onpointerdown: {
                        let name = name.clone();
                        move |evt: Event<PointerData>| {
                            evt.stop_propagation();
                            evt.prevent_default();
                            let p = evt.client_coordinates();
                            drag.set(Some((name.clone(), p.x, p.y)));
                        }
                    },
                    "{name}"
                    if turnable.read().contains(&name) {
                        button {
                            class: "mdb-group-fold mdb-group-turn",
                            title: if across.read().contains(&name) { "lay out top to bottom" } else { "lay out left to right" },
                            onpointerdown: move |evt| evt.stop_propagation(),
                            onclick: {
                                let name = name.clone();
                                move |evt: Event<MouseData>| {
                                    evt.stop_propagation();
                                    across.with_mut(|a| {
                                        if !a.remove(&name) {
                                            a.insert(name.clone());
                                        }
                                    });
                                    if let Some(m) = current.peek().clone() {
                                        save_across(&m, &across.peek());
                                    }
                                }
                            },
                            if across.read().contains(&name) { "↕" } else { "↔" }
                        }
                    }
                    button {
                        class: "mdb-group-fold",
                        title: if collapsed.read().contains(&format!("group:{name}")) { "unfold the group" } else { "fold the group into one node" },
                        onpointerdown: move |evt| evt.stop_propagation(),
                        onclick: {
                            let key = format!("group:{name}");
                            move |evt: Event<MouseData>| {
                                evt.stop_propagation();
                                collapsed.with_mut(|c| {
                                    if !c.remove(&key) {
                                        c.insert(key.clone());
                                    }
                                });
                            }
                        },
                        if collapsed.read().contains(&format!("group:{name}")) { "+" } else { "-" }
                    }
                }
            }
        }
    }
}

#[component]
fn DetailInset() -> Element {
    use_overlay_inset(Side::Right, DOCK_W);
    rsx! {}
}

#[component]
fn Legend(map: MapFile) -> Element {
    let node_kinds: BTreeSet<String> = map.nodes.iter().filter_map(|n| n.kind.clone()).collect();
    let edge_kinds: BTreeSet<String> = map
        .edges
        .iter()
        .filter_map(|e| e.kind.clone())
        .filter(|k| !undrawn(k))
        .collect();
    use_overlay_inset(Side::Left, 150.0);
    if node_kinds.is_empty() && edge_kinds.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "mdb-legend", onpointerdown: move |evt| evt.stop_propagation(),
            if !node_kinds.is_empty() {
                div { class: "mdb-legend-head", "nodes" }
                for k in node_kinds {
                    div { key: "n{k}", class: "mdb-legend-row",
                        span { class: "mdb-swatch", style: "background: {kind_color(Some(&k))};" }
                        span { "{k}" }
                    }
                }
            }
            if !edge_kinds.is_empty() {
                div { class: "mdb-legend-head", "edges" }
                for k in edge_kinds {
                    div { key: "e{k}", class: "mdb-legend-row",
                        span {
                            class: "mdb-line",
                            style: if k == "queues" {
                                format!("background: repeating-linear-gradient(90deg, {c} 0 5px, transparent 5px 9px);", c = kind_color(Some(&k)))
                            } else {
                                format!("background: {};", kind_color(Some(&k)))
                            },
                        }
                        span { "{k}" }
                    }
                }
            }
        }
    }
}

#[component]
fn Detail(
    map: MapFile,
    id: String,
    on_hide: EventHandler<()>,
    on_open: EventHandler<String>,
) -> Element {
    let picks = use_context::<TablePicks>().0;
    let Some(node) = map.nodes.iter().find(|n| n.id == id).cloned() else {
        return rsx! {};
    };
    if let Some(t) = node.table.clone() {
        let pick = picks.read().get(&node.id).copied();
        let (title, lines) = match pick {
            Some(p) => pick_detail(&t, p),
            None => (
                node.label().to_string(),
                vec![(
                    "pick".to_string(),
                    "click a row (data), a column (system), or a cell to inspect its chain"
                        .to_string(),
                )],
            ),
        };
        return rsx! {
            aside {
                class: "mdb-detail",
                onpointerdown: move |e| e.stop_propagation(),
                onwheel: move |e| e.stop_propagation(),
                ondoubleclick: move |e| e.stop_propagation(),
                div { class: "mdb-detail-head",
                    h2 { style: "border-color: {kind_color(node.kind.as_deref())};", "{title}" }
                    button { class: "mdb-btn mdb-close", aria_label: "collapse", title: "collapse the detail panel", onclick: move |_| on_hide.call(()), "›" }
                }
                dl { class: "mdb-detail-wide",
                    for (i, (k, v)) in lines.into_iter().enumerate() {
                        dt { key: "k{i}", "{k}" }
                        dd { "{v}" }
                    }
                }
            }
        };
    }
    let label_of = |nid: &str| {
        map.nodes
            .iter()
            .find(|n| n.id == nid)
            .map(|n| n.label().to_string())
            .unwrap_or_else(|| nid.to_string())
    };
    let incoming: Vec<(String, Option<String>, Option<String>)> = map
        .edges
        .iter()
        .filter(|e| e.to == id)
        .map(|e| (label_of(&e.from), e.label.clone(), e.kind.clone()))
        .collect();
    let outgoing: Vec<(String, Option<String>, Option<String>)> = map
        .edges
        .iter()
        .filter(|e| e.from == id)
        .map(|e| (label_of(&e.to), e.label.clone(), e.kind.clone()))
        .collect();
    let color = kind_color(node.kind.as_deref());
    rsx! {
        aside {
            class: "mdb-detail",
            onpointerdown: move |evt| evt.stop_propagation(),
            onwheel: move |evt| evt.stop_propagation(),
            ondoubleclick: move |evt| evt.stop_propagation(),
            div { class: "mdb-detail-head",
                h2 { style: "border-color: {color};", "{node.label()}" }
                button { class: "mdb-btn mdb-close", aria_label: "collapse", title: "collapse the detail panel", onclick: move |_| on_hide.call(()), "›" }
            }
            dl {
                dt { "id" } dd { code { "{node.id}" } }
                dt { "label" } dd { "{node.label()}" }
                dt { "kind" } dd { "{node.kind.clone().unwrap_or_else(|| \"-\".into())}" }
                dt { "group" } dd { "{node.group.clone().unwrap_or_else(|| \"-\".into())}" }
                dt { "note" } dd { "{node.note.clone().unwrap_or_else(|| \"-\".into())}" }
                if !node.entities.is_empty() {
                    dt { "entities" }
                    dd {
                        ul { class: "mdb-entities",
                            for (i, en) in node.entities.iter().enumerate() {
                                li { key: "{i}",
                                    strong { "{en.name}" }
                                    if let Some(via) = en.via.as_deref() {
                                        div { class: "mdb-via", code { "{via}" } }
                                    }
                                    if let Some(src) = en.source.as_deref() {
                                        div { class: "mdb-via", code { class: "mdb-source", "{src}" } }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(c) = node.krate.clone() {
                    dt { "crate" }
                    dd { code { "{c}" } }
                }
                dt { "source" }
                dd {
                    if let Some(src) = node.source.clone() {
                        code { class: "mdb-source", "{src}" }
                    } else {
                        span { class: "mdb-unsourced", "not traced to code" }
                    }
                }
            }
            if let Some(target) = node.opens.clone() {
                button {
                    class: "mdb-btn mdb-open",
                    onclick: move |_| on_open.call(target.clone()),
                    "open ↳ {target.trim_end_matches(\".json\")}"
                }
            }
            EdgeList { title: "incoming", arrow: "<-", rows: incoming }
            EdgeList { title: "outgoing", arrow: "->", rows: outgoing }
        }
    }
}

#[component]
fn EdgeList(
    title: String,
    arrow: String,
    rows: Vec<(String, Option<String>, Option<String>)>,
) -> Element {
    rsx! {
        div { class: "mdb-edges",
            h3 { "{title} ({rows.len()})" }
            if rows.is_empty() {
                div { class: "mdb-empty", "none" }
            }
            for (i, (other, label, kind)) in rows.into_iter().enumerate() {
                div { key: "{i}", class: "mdb-edge-row",
                    span { class: "mdb-line", style: "background: {kind_color(kind.as_deref())};" }
                    span { class: "mdb-edge-text",
                        "{arrow} {other}"
                        if let Some(l) = label.as_ref() { span { class: "mdb-edge-label", " · {l}" } }
                        if let Some(k) = kind.as_ref() { span { class: "mdb-edge-kind", " ({k})" } }
                    }
                }
            }
        }
    }
}

#[component]
fn SeqHandles(nodes: Signal<Vec<FlowNode>>) -> Element {
    let mut core = use_context::<FlowCore>();
    const OURS: [(&str, HandleKind, Side, f64); 4] = [
        ("seq-in", HandleKind::Target, Side::Top, 0.5),
        ("seq-out", HandleKind::Source, Side::Bottom, 0.5),
        ("back-out", HandleKind::Source, Side::Left, 0.7),
        ("back-in", HandleKind::Target, Side::Left, 0.3),
    ];
    use_effect(move || {
        let ids: HashSet<String> = nodes.read().iter().map(|n| n.id.clone()).collect();
        let mut want: HashMap<HandleKey, HandleGeom> = HashMap::new();
        for id in &ids {
            for (hid, kind, side, offset) in OURS {
                want.insert(
                    HandleKey {
                        node: id.clone(),
                        kind,
                        id: hid.to_string(),
                    },
                    HandleGeom { side, offset },
                );
            }
        }
        let is_ours =
            |k: &HandleKey| OURS.iter().any(|(hid, kind, _, _)| k.id == *hid && k.kind == *kind);
        let current = core.handles.peek().clone();
        let stale = current.keys().any(|k| is_ours(k) && !want.contains_key(k));
        let missing = want.iter().any(|(k, g)| current.get(k) != Some(g));
        if stale || missing {
            core.handles.with_mut(|h| {
                h.retain(|k, _| !is_ours(k));
                h.extend(want);
            });
        }
    });
    rsx! {}
}

fn fan_path(
    src: Option<Rect>,
    dst: Option<Rect>,
    sel_is_source: bool,
    lane: usize,
    of: usize,
    fallback: (Point, Point),
) -> (String, f64, f64) {
    let (Some(a), Some(b)) = (src, dst) else {
        let (s, t) = fallback;
        return (
            format!("M {} {} L {} {}", s.x, s.y, t.x, t.y),
            (s.x + t.x) / 2.0,
            (s.y + t.y) / 2.0,
        );
    };
    let (sel, other) = if sel_is_source { (a, b) } else { (b, a) };
    let cx = |r: Rect| r.x + r.width / 2.0;
    let right = cx(other) > cx(sel);
    let sx = if right { sel.x + sel.width } else { sel.x };
    let sy = sel.y + sel.height * (lane as f64 + 1.0) / (of as f64 + 1.0);
    let ox = if right { other.x } else { other.x + other.width };
    let oy = other.y + other.height / 2.0;
    let (p, q) = if sel_is_source {
        ((sx, sy), (ox, oy))
    } else {
        ((ox, oy), (sx, sy))
    };
    let (lx, ly) = (sx + (ox - sx) * 0.75, sy + (oy - sy) * 0.75 - 4.0);
    (format!("M {} {} L {} {}", p.0, p.1, q.0, q.1), lx, ly)
}

#[component]
fn MapEdgeView(ctx: EdgeViewCtx) -> Element {
    let style = ctx.edge.style.clone().unwrap_or_default();
    let off = use_context::<DeskLit>().0.read().as_ref().is_some_and(|l| {
        !(l.nodes.contains(&ctx.edge.source) && l.nodes.contains(&ctx.edge.target))
    });
    let path_class = if off {
        "df-edge-path mdb-edge-off"
    } else {
        "df-edge-path"
    };
    let label_class = if off {
        "df-edge-label mdb-edge-off"
    } else {
        "df-edge-label"
    };
    let cross = ctx.edge.class.as_deref().is_some_and(|c| c.contains("mdb-cross"));
    let core = use_context::<FlowCore>();
    let groups = use_context::<Signal<HashMap<String, String>>>();
    let lane = ctx
        .edge
        .class
        .as_deref()
        .filter(|c| c.contains("mdb-rel"))
        .and_then(|c| {
            c.split_whitespace()
                .find_map(|w| w.strip_prefix("lane-")?.parse::<usize>().ok())
        });
    if let Some(lane) = lane {
        let class = ctx.edge.class.clone().unwrap_or_default();
        let of = class
            .split_whitespace()
            .find_map(|w| w.strip_prefix("of-")?.parse::<usize>().ok())
            .unwrap_or(1);
        let sel_is_source = class.contains("sel-from");
        let rect = |id: &str| {
            core.geoms
                .read()
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.rect)
        };
        let (d, lx, ly) = fan_path(
            rect(&ctx.edge.source),
            rect(&ctx.edge.target),
            sel_is_source,
            lane,
            of,
            (ctx.source, ctx.target),
        );
        return rsx! {
            path { class: path_class, d: "{d}", "marker-end": ctx.marker_end.clone(), style: "{style}", fill: "none" }
            if let Some(label) = ctx.edge.label.as_deref() {
                text { class: "{label_class} mdb-rel-label", x: lx, y: ly, "{label}" }
            }
        };
    }
    let d = if cross {
        let (s, t) = (ctx.source, ctx.target);
        let extent = |id: &str| -> Option<Rect> {
            let gs = groups.read();
            let g = gs.get(id)?;
            core.geoms
                .read()
                .iter()
                .filter(|n| gs.get(&n.id) == Some(g))
                .map(|n| n.rect)
                .reduce(|a, b| a.union(&b))
        };
        let from = extent(&ctx.edge.source);
        let to = extent(&ctx.edge.target);
        let below = from.map(|r| r.y + r.height + 8.0).unwrap_or(s.y + 16.0);
        let gx = match (from, to) {
            (Some(a), Some(b)) => (a.x + a.width + b.x) / 2.0,
            _ => t.x - 30.0,
        };
        format!("M {} {} V {} H {} V {} H {}", s.x, s.y, below, gx, t.y, t.x)
    } else {
        ctx.path.d.clone()
    };
    rsx! {
        path { class: path_class, d: "{d}", "marker-end": ctx.marker_end.clone(), style: "{style}", fill: "none" }
        if let Some(label) = ctx.edge.label.as_deref() {
            text { class: label_class, x: ctx.path.label.x, y: ctx.path.label.y, "{label}" }
        }
    }
}
