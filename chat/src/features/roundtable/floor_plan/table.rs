//! The Round Table ellipse: blocks, routed resource connections, doors, ties, and desk links.

use std::collections::HashMap;

use dioxus::prelude::*;
use feat_roundtable::{
    doc::{BlockKind, FloorPlan, LinkRow, Side},
    fit::Fit,
    route::{self, Rect, Router},
};

use super::room::{DESK_HH, DESK_HW, WallBox};

pub const CHAR: f64 = 0.13;
pub const ROW: f64 = 0.42;
const LETTER: f64 = 0.56;

pub const RESOURCE_COLOURS: [&str; 6] = [
    "#7aa2ff", "#4cc2b0", "#d9a3c8", "#e0b46a", "#9fc06a", "#6cc6e8",
];

const SHARED_NAMED: usize = 3;
const CLEAR_DESK: f64 = 7.0;
const CLEAR_MIDDLE: f64 = 8.0;
const CLEAR_NAME: f64 = 3.0;
const LABEL_H: f64 = 14.0;

pub fn name_size(scale: f64) -> f64 {
    (CHAR * scale / LETTER).clamp(8.0, 12.5)
}

pub fn text_width(text: &str, px: f64, bold: bool) -> f64 {
    #[cfg(target_arch = "wasm32")]
    if let Some(w) = measured(text, px, bold) {
        return w;
    }
    text.chars().count() as f64 * px * if bold { 0.62 } else { LETTER }
}

#[cfg(target_arch = "wasm32")]
fn measured(text: &str, px: f64, bold: bool) -> Option<f64> {
    use std::cell::RefCell;
    use wasm_bindgen::JsCast;
    thread_local! {
        static PEN: RefCell<Option<web_sys::CanvasRenderingContext2d>> = const { RefCell::new(None) };
    }
    PEN.with(|pen| {
        let mut pen = pen.borrow_mut();
        if pen.is_none() {
            let canvas = web_sys::window()?
                .document()?
                .create_element("canvas")
                .ok()?
                .dyn_into::<web_sys::HtmlCanvasElement>()
                .ok()?;
            *pen = canvas
                .get_context("2d")
                .ok()??
                .dyn_into::<web_sys::CanvasRenderingContext2d>()
                .ok();
        }
        let ctx = pen.as_ref()?;
        ctx.set_font(&format!(
            "{} {px:.2}px Inter, \"Segoe UI\", Helvetica, Arial, sans-serif",
            if bold { 700 } else { 400 }
        ));
        ctx.measure_text(text).ok().map(|m| m.width())
    })
}

pub fn resource_colours(plan: &FloorPlan) -> Vec<(String, String, &'static str)> {
    let mut out: Vec<(String, String, &'static str)> = Vec::new();
    for c in &plan.connections {
        if !out.iter().any(|(r, _, _)| *r == c.resource) {
            let colour = RESOURCE_COLOURS[out.len() % RESOURCE_COLOURS.len()];
            out.push((c.resource.clone(), c.name.clone(), colour));
        }
    }
    out
}

pub fn crossed_doors(plan: &FloorPlan) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in &plan.connections {
        if let Some(d) = &c.door
            && !out.contains(d)
            && plan.doors.iter().any(|x| &x.name == d)
        {
            out.push(d.clone());
        }
    }
    out
}

pub fn block_words(name: &str, count: u32) -> (String, String) {
    (name.to_string(), count.to_string())
}

pub fn bundles(links: &[LinkRow]) -> Vec<Vec<LinkRow>> {
    let mut order: Vec<(String, String)> = Vec::new();
    let mut out: HashMap<(String, String), Vec<LinkRow>> = HashMap::new();
    for l in links {
        let k = if l.between_programs() || l.from <= l.to {
            (l.from.clone(), l.to.clone())
        } else {
            (l.to.clone(), l.from.clone())
        };
        if !out.contains_key(&k) {
            order.push(k.clone());
        }
        out.entry(k).or_default().push(l.clone());
    }
    order
        .into_iter()
        .map(|k| out.remove(&k).unwrap_or_default())
        .collect()
}

pub fn bundle_words(g: &[LinkRow], crossings: &HashMap<String, u32>) -> (String, String) {
    let first = &g[0];
    if first.between_programs() {
        if g.len() == 1 {
            return (
                first.name.trim_end_matches(" (a stream)").to_string(),
                if first.stream {
                    "a stream".into()
                } else {
                    String::new()
                },
            );
        }
        let streams = g.iter().filter(|l| l.stream).count();
        let asks = g.len() - streams;
        let mut w = Vec::new();
        if asks > 0 {
            w.push(format!("{asks} {}", if asks == 1 { "request" } else { "requests" }));
        }
        if streams > 0 {
            w.push(format!("{streams} {}", if streams == 1 { "stream" } else { "streams" }));
        }
        return (w.join(" + "), String::new());
    }
    let mut names: Vec<&LinkRow> = Vec::new();
    for l in g {
        if !names.iter().any(|x| x.name == l.name) {
            names.push(l);
        }
    }
    names.sort_by_key(|l| std::cmp::Reverse(crossings.get(&l.name).copied().unwrap_or(0)));
    let shown: Vec<&str> = names
        .iter()
        .take(SHARED_NAMED)
        .map(|l| l.name.as_str())
        .collect();
    let more = if names.len() > SHARED_NAMED { ", ..." } else { "" };
    (format!("{} shared", names.len()), format!("{}{more}", shown.join(", ")))
}

fn pill_width(name: &str, crossings: u32) -> f64 {
    text_width(name, 11.5, true) + 6.0 + text_width(&crossings.to_string(), 10.5, true) + 20.0
}

#[derive(Clone, PartialEq, Debug)]
struct Mark {
    piece: String,
    at: (f64, f64),
    kind: BlockKind,
    name: String,
    count: String,
    full: String,
    name_at: (f64, f64),
    west: bool,
    count_box: (f64, f64, f64, f64),
    words: Rect,
}

fn marks(plan: &FloorPlan, fit: &Fit) -> (Vec<Mark>, f64, f64) {
    let size = name_size(fit.scale);
    let mark = (ROW * fit.scale * 0.5).clamp(6.0, 11.0);
    let half = mark / 2.0;
    let out = plan
        .blocks
        .iter()
        .map(|b| {
            let at = fit.to_screen(b.x as f64, b.z as f64);
            let (name, count) = block_words(&b.name, b.count);
            let (nw, cw) = (
                text_width(&name, size, false),
                text_width(&count, size * 0.88, true),
            );
            let (bw, bh) = (cw + 7.0, (size * 1.3).round());
            let west = b.words_west();
            let (name_at, bx, left, right) = if west {
                let bx = at.0 - half - 4.0 - bw;
                ((bx - 4.0, at.1 + size * 0.36), bx, bx - 4.0 - nw, at.0 + half)
            } else {
                let nx = at.0 + half + 4.0;
                ((nx, at.1 + size * 0.36), nx + nw + 4.0, at.0 - half, nx + nw + 4.0 + bw)
            };
            let h = bh.max(mark);
            Mark {
                piece: b.piece.clone(),
                at,
                kind: b.kind,
                name,
                count,
                full: format!("{} (select it for its items)", b.full),
                name_at,
                west,
                count_box: (bx, at.1 - bh / 2.0, bw, bh),
                words: (left, at.1 - h / 2.0, right, at.1 + h / 2.0),
            }
        })
        .collect();
    (out, size, mark)
}

#[derive(Clone, PartialEq, Debug)]
struct Drawn {
    d: String,
    class: &'static str,
    colour: Option<&'static str>,
    title: String,
    dot: Option<(f64, f64)>,
}

#[derive(Clone, PartialEq, Debug)]
struct Label {
    name: String,
    words: String,
    at: (f64, f64),
    width: f64,
    class: &'static str,
    title: String,
}

#[component]
pub fn TableTop(
    plan: FloorPlan,
    fit: Fit,
    desks: HashMap<String, (f64, f64)>,
    ends: HashMap<String, (f64, f64)>,
    taken: Vec<(f64, f64, f64, f64)>,
    middle: (f64, f64, f64, f64),
    walls: Vec<WallBox>,
    selected: Option<String>,
    on_select: EventHandler<String>,
) -> Element {
    let (cx, cy) = fit.to_screen(plan.table.x as f64, plan.table.z as f64);
    let (rx, ry) = (
        plan.table.rx as f64 * fit.scale,
        plan.table.rz as f64 * fit.scale,
    );
    let name_of = |piece: &str| {
        plan.desks
            .iter()
            .find(|d| d.piece == piece)
            .map(|d| d.name.clone())
            .unwrap_or_default()
    };
    let (marks, size, mark) = marks(&plan, &fit);
    let half = mark / 2.0;
    let row = ROW * fit.scale;
    let at: HashMap<&str, usize> = marks
        .iter()
        .enumerate()
        .map(|(i, m)| (m.piece.as_str(), i))
        .collect();

    let marked = crossed_doors(&plan);
    let crossings: HashMap<String, u32> = plan
        .doors
        .iter()
        .map(|d| (d.name.clone(), d.crossings))
        .collect();
    let doors: Vec<(String, (f64, f64), String, f64)> = plan
        .doors
        .iter()
        .filter(|d| marked.contains(&d.name))
        .map(|d| {
            let cross = if d.crossings == 1 {
                "1 crossing".to_string()
            } else {
                format!("{} crossings", d.crossings)
            };
            let by = name_of(&d.declared_by);
            let by = if by.is_empty() {
                String::new()
            } else {
                format!(" · declared by {by}")
            };
            let title = format!("door {} onto {} · {cross}{by}", d.name, d.onto);
            (
                d.name.clone(),
                fit.to_screen(d.x as f64, d.z as f64),
                title,
                pill_width(&d.name, d.crossings),
            )
        })
        .collect();
    let door_at: HashMap<&str, (f64, f64)> =
        doors.iter().map(|(n, p, _, _)| (n.as_str(), *p)).collect();
    let pill = |(x, y): (f64, f64), w: f64| -> Rect { (x - w / 2.0, y - 11.0, x + w / 2.0, y + 11.0) };

    let desk_box = |&(x, y): &(f64, f64)| -> Rect { (x - DESK_HW, y - DESK_HH, x + DESK_HW, y + DESK_HH) };
    let row_box = |m: &Mark| -> Rect { (m.words.0, m.at.1 - row / 2.0, m.words.2, m.at.1 + row / 2.0) };
    let grow = |r: Rect, g: f64| -> Rect { (r.0 - g, r.1 - g, r.2 + g, r.3 + g) };
    let mut around: Vec<Rect> = Vec::new();
    around.extend(desks.values().map(|p| grow(desk_box(p), CLEAR_DESK)));
    around.push(grow(middle, CLEAR_MIDDLE));
    around.extend(marks.iter().map(|m| grow(row_box(m), CLEAR_NAME)));
    around.extend(doors.iter().map(|(_, p, _, w)| grow(pill(*p, *w), CLEAR_NAME)));
    around.extend(taken.iter().filter(|r| **r != middle).map(|r| grow(*r, CLEAR_NAME)));
    let router = Router::new(&around, 0.0);

    let port = |i: usize| -> (f64, f64) {
        let m = &marks[i];
        let out = CLEAR_NAME + 2.5;
        if m.west {
            (m.words.2 + out, m.at.1)
        } else {
            (m.words.0 - out, m.at.1)
        }
    };
    let way = |a: (f64, f64),
               a_block: Option<usize>,
               b: (f64, f64),
               b_block: Option<usize>|
     -> Vec<(f64, f64)> {
        let (pa, pb) = (a_block.map(port).unwrap_or(a), b_block.map(port).unwrap_or(b));
        let mut pts = Vec::new();
        if a_block.is_some() {
            pts.push(a);
        }
        pts.extend(router.route(pa, pb));
        if b_block.is_some() {
            pts.push(b);
        }
        pts
    };
    let cut_desks = |pts: Vec<(f64, f64)>, a: Option<&(f64, f64)>, b: Option<&(f64, f64)>| {
        let pts = match a {
            Some(p) => route::leave_start(&pts, desk_box(p)),
            None => pts,
        };
        match b {
            Some(p) => route::enter_end(&pts, desk_box(p)),
            None => pts,
        }
    };

    let wall_side: HashMap<&str, Side> = plan
        .walls
        .iter()
        .map(|w| (w.name.as_str(), w.wall))
        .collect();
    let colours = resource_colours(&plan);
    let colour_of = |r: &str| {
        colours
            .iter()
            .find(|(x, _, _)| x == r)
            .map(|c| c.2)
            .unwrap_or(RESOURCE_COLOURS[0])
    };
    let end_of = |piece: &str| -> Option<((f64, f64), Option<usize>, Option<(f64, f64)>)> {
        if let Some(name) = piece.strip_prefix("wall:") {
            return walls.iter().find(|b| b.name == name).map(|b| {
                (
                    b.port(wall_side.get(name).copied().unwrap_or(Side::North)),
                    None,
                    None,
                )
            });
        }
        if let Some(&i) = at.get(piece) {
            return Some((marks[i].at, Some(i), None));
        }
        desks.get(piece).map(|&d| (d, None, Some(d)))
    };

    let mut lines: Vec<Drawn> = Vec::new();
    let mut polys: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut seen: Vec<(String, String, Option<String>)> = Vec::new();
    for c in &plan.connections {
        let key = (
            c.from.clone(),
            c.to.clone(),
            c.door.clone().filter(|d| door_at.contains_key(d.as_str())),
        );
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let (Some((a, ab, ad)), Some((b, bb, bd))) = (end_of(&c.from), end_of(&c.to)) else {
            continue;
        };
        let pts = match c.door.as_deref().and_then(|d| door_at.get(d).copied()) {
            Some(m) => {
                let mut p = way(a, ab, m, None);
                p.pop();
                p.extend(way(m, None, b, bb));
                p
            }
            None => way(a, ab, b, bb),
        };
        let pts = cut_desks(pts, ad.as_ref(), bd.as_ref());
        polys.push(pts.clone());
        let through = c
            .door
            .as_deref()
            .map(|d| format!(" through the door {d}"))
            .unwrap_or_default();
        let lit = selected
            .as_deref()
            .is_some_and(|s| s == c.from || s == c.to);
        lines.push(Drawn {
            d: route::rounded(&pts, 8.0),
            class: if lit { "rt-conn rt-conn-lit" } else { "rt-conn" },
            colour: Some(colour_of(&c.resource)),
            title: format!(
                "{}: {} -> {}{through}",
                c.name,
                end_name(&plan, &c.from),
                end_name(&plan, &c.to)
            ),
            dot: None,
        });
    }

    let mut ties: Vec<(String, String)> = Vec::new();
    let mut seen_ties: Vec<(usize, usize)> = Vec::new();
    for t in &plan.ties {
        let (Some(&i), Some(&j)) = (at.get(t.from.as_str()), at.get(t.to.as_str())) else {
            continue;
        };
        let words = format!("{} {} {}", marks[i].name, t.does, marks[j].name);
        if let Some(k) = seen_ties.iter().position(|&p| p == (i, j)) {
            ties[k].1.push_str(&format!("\n{words}"));
            continue;
        }
        seen_ties.push((i, j));
        let pts = way(marks[i].at, Some(i), marks[j].at, Some(j));
        ties.push((route::rounded(&pts, 6.0), words));
        polys.push(pts);
    }

    let mut labels: Vec<Label> = Vec::new();
    let mut placed: Vec<Rect> = Vec::new();
    let mut avoid: Vec<Rect> = taken.clone();
    avoid.extend(desks.values().map(desk_box));
    avoid.extend(marks.iter().map(|m| m.words));
    avoid.extend(doors.iter().map(|(_, p, _, w)| pill(*p, *w)));
    let groups = bundles(&plan.links);
    let mut arriving: HashMap<String, usize> = HashMap::new();
    for g in groups.iter().filter(|g| g[0].between_programs()) {
        *arriving.entry(g[0].to.clone()).or_insert(0) += 1;
    }
    let mut arrived: HashMap<String, usize> = HashMap::new();
    let mut ordered = groups.clone();
    ordered.sort_by_key(|g| !g[0].between_programs());
    let mut ways: Vec<(&Vec<LinkRow>, Vec<(f64, f64)>)> = Vec::new();
    for g in &ordered {
        let first = &g[0];
        let programs = first.between_programs();
        let Some(&a) = desks.get(&first.from) else {
            continue;
        };
        let b = if programs {
            let Some(&e) = ends.get(&first.to) else {
                continue;
            };
            let n = arriving.get(&first.to).copied().unwrap_or(1);
            let k = arrived.entry(first.to.clone()).or_insert(0);
            let y = e.1 + (*k as f64 - (n as f64 - 1.0) / 2.0) * 12.0;
            *k += 1;
            (e.0, y)
        } else {
            let Some(&b) = desks.get(&first.to) else {
                continue;
            };
            b
        };
        let pts = cut_desks(router.route(a, b), Some(&a), (!programs).then_some(&b));
        polys.push(pts.clone());
        ways.push((g, pts));
    }
    for (g, pts) in ways {
        let first = &g[0];
        let programs = first.between_programs();
        let title = g
            .iter()
            .map(|l| link_words(l, &name_of(&l.from), &name_of(&l.to)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let (name, words) = bundle_words(g, &crossings);
        let width = if programs {
            name.chars().count() as f64 * 7.2
        } else {
            text_width(&name, 12.0, true)
        } + if words.is_empty() {
            0.0
        } else {
            text_width(&format!(" · {words}"), 12.0, false)
        };
        let mut free = avoid.clone();
        free.extend(placed.iter().copied());
        let others: Vec<Vec<(f64, f64)>> = polys.iter().filter(|p| **p != pts).cloned().collect();
        let sz = (width, LABEL_H);
        let spot = route::label_on(&pts, sz, &free, &others)
            .or_else(|| route::label_on(&pts, sz, &free, &[]))
            .or_else(|| route::label_near(&pts, sz, &free, &others))
            .or_else(|| route::label_near(&pts, sz, &free, &[]));
        if let Some(p) = spot {
            placed.push((
                p.0 - width / 2.0 - 3.0,
                p.1 - LABEL_H / 2.0 - 2.0,
                p.0 + width / 2.0 + 3.0,
                p.1 + LABEL_H / 2.0 + 2.0,
            ));
            let class = if programs {
                "rt-link-label rt-link-label-programs"
            } else {
                "rt-link-label"
            };
            labels.push(Label {
                name,
                words,
                at: p,
                width,
                class,
                title: title.clone(),
            });
        }
        let dot = (!programs).then(|| pts[0]);
        lines.push(Drawn {
            d: route::rounded(&pts, 10.0),
            class: if programs {
                "rt-link rt-link-programs"
            } else {
                "rt-link rt-link-desks"
            },
            colour: None,
            title,
            dot,
        });
    }

    rsx! {
        ellipse { class: "rt-table", cx: "{cx}", cy: "{cy}", rx: "{rx}", ry: "{ry}" }
        for (i, (d, words)) in ties.iter().enumerate() {
            path { key: "t{i}", class: "rt-tie", d: "{d}",
                title { "{words}" }
            }
        }
        for (i, l) in lines.iter().enumerate() {
            g { key: "l{i}", class: if l.colour.is_some() { "rt-conn-g" } else { "rt-link-g" },
                title { "{l.title}" }
                path { class: if l.colour.is_some() { "rt-conn-hit" } else { "rt-link-hit" }, d: "{l.d}" }
                if let Some(colour) = l.colour {
                    path { class: "{l.class}", d: "{l.d}", stroke: "{colour}" }
                } else {
                    path { class: "{l.class}", d: "{l.d}" }
                }
                if let Some((x, y)) = l.dot {
                    circle { class: "rt-link-dot", cx: "{x:.1}", cy: "{y:.1}", r: "4" }
                }
            }
        }
        for m in marks.iter() {
            g { key: "{m.piece}",
                class: if selected.as_deref() == Some(m.piece.as_str()) { "rt-block rt-block-selected" } else { "rt-block" },
                "data-piece": "{m.piece}",
                onclick: {
                    let piece = m.piece.clone();
                    move |e: MouseEvent| {
                        e.stop_propagation();
                        on_select.call(piece.clone());
                    }
                },
                title { "{m.full}" }
                if m.kind == BlockKind::System {
                    rect { class: "rt-block-system", x: "{m.at.0 - half:.1}", y: "{m.at.1 - half:.1}", width: "{mark:.1}", height: "{mark:.1}", rx: "2" }
                } else {
                    circle { class: "rt-block-entity", cx: "{m.at.0:.1}", cy: "{m.at.1:.1}", r: "{half:.1}" }
                }
                text { class: "rt-block-name", x: "{m.name_at.0:.1}", y: "{m.name_at.1:.1}", font_size: "{size:.1}",
                    text_anchor: if m.west { "end" } else { "start" },
                    "{m.name}"
                }
                rect { class: "rt-block-count-box", x: "{m.count_box.0:.1}", y: "{m.count_box.1:.1}", width: "{m.count_box.2:.1}", height: "{m.count_box.3:.1}", rx: "3" }
                text { class: "rt-block-count", x: "{m.count_box.0 + m.count_box.2 / 2.0:.1}", y: "{m.name_at.1:.1}", font_size: "{size * 0.88:.1}", text_anchor: "middle",
                    "{m.count}"
                }
            }
        }
        for (i, (name, (x, y), title, w)) in doors.iter().enumerate() {
            g { key: "d{i}", class: "rt-door",
                title { "{title}" }
                rect { x: "{x - w / 2.0:.1}", y: "{y - 10.0:.1}", width: "{w:.1}", height: "20", rx: "10" }
                {
                    let n = crossings.get(name).copied().unwrap_or(0);
                    let nw = text_width(&n.to_string(), 10.5, true);
                    let left = x - w / 2.0 + 10.0;
                    rsx! {
                        text { class: "rt-door-name", x: "{left:.1}", y: "{y + 4.0:.1}", "{name}" }
                        text { class: "rt-door-cross", x: "{x + w / 2.0 - 10.0 - nw:.1}", y: "{y + 4.0:.1}", "{n}" }
                    }
                }
            }
        }
        for (i, l) in labels.iter().enumerate() {
            rect { key: "y{i}", class: "rt-link-tag", x: "{l.at.0 - l.width / 2.0 - 5.0:.1}", y: "{l.at.1 - 9.0:.1}", width: "{l.width + 10.0:.1}", height: "18", rx: "4" }
        }
        for (i, l) in labels.iter().enumerate() {
            text { key: "x{i}", class: "{l.class}", x: "{l.at.0:.1}", y: "{l.at.1 + 4.0:.1}", text_anchor: "middle",
                title { "{l.title}" }
                tspan { class: "rt-link-name", "{l.name}" }
                if !l.words.is_empty() {
                    tspan { class: "rt-link-words", " · {l.words}" }
                }
            }
        }
    }
}

fn end_name(plan: &FloorPlan, piece: &str) -> String {
    if let Some(w) = piece.strip_prefix("wall:") {
        return w.to_string();
    }
    plan.blocks
        .iter()
        .find(|b| b.piece == piece)
        .map(|b| b.name.clone())
        .or_else(|| {
            plan.desks
                .iter()
                .find(|d| d.piece == piece)
                .map(|d| format!("desk {}", d.name))
        })
        .unwrap_or_else(|| piece.to_string())
}

fn link_words(l: &LinkRow, from: &str, to: &str) -> String {
    let parts = if l.parts.is_empty() {
        String::new()
    } else {
        format!("\n{}", l.parts.join("\n"))
    };
    if l.between_programs() {
        let address = l.to.trim_start_matches("elsewhere:");
        format!(
            "{from} asks {address}: {} (made at {}) · {}{parts}",
            l.name, l.made, l.words
        )
    } else {
        format!("{}: made in {from} ({}) · {to}: {}{parts}", l.name, l.made, l.words)
    }
}
