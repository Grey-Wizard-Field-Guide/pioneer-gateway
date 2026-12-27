//! Room floor, walls (libraries north, devices south), entrance, and program ring arcs.

use std::collections::HashMap;

use dioxus::prelude::*;
use feat_roundtable::{
    doc::{FloorPlan, Side, WallKind},
    fit::{self, Fit},
};

#[derive(Clone, PartialEq, Debug)]
pub struct WallBox {
    pub name: String,
    pub kind: WallKind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl WallBox {
    pub fn port(&self, side: Side) -> (f64, f64) {
        match side {
            Side::South => (self.x + self.w / 2.0, self.y),
            _ => (self.x + self.w / 2.0, self.y + self.h),
        }
    }
}

const WALL_FONT_W: f64 = 7.2;
const WALL_H: f64 = 22.0;
const WALL_ROW: f64 = 27.0;
const WALL_IN: f64 = 9.0;

pub fn wall_boxes(plan: &FloorPlan, f: &Fit, desks: &HashMap<String, (f64, f64)>) -> Vec<WallBox> {
    let (x0, y0) = f.to_screen(0.0, 0.0);
    let (x1, y1) = f.to_screen(plan.room.width as f64, plan.room.depth as f64);
    let mut out = Vec::new();
    for side in [Side::North, Side::South] {
        let rows: Vec<_> = plan.walls.iter().filter(|w| w.wall == side).collect();
        let items: Vec<(Option<f64>, f64)> = rows
            .iter()
            .map(|w| {
                (
                    desks.get(&w.beside).map(|p| p.0),
                    w.name.chars().count() as f64 * WALL_FONT_W + 18.0,
                )
            })
            .collect();
        let mut placed = fit::pack_wall(&items, x0 + 12.0, x1 - 12.0, 8.0, 6);
        let row_y = |row: usize| match side {
            Side::South => y1 - WALL_IN - WALL_H - row as f64 * WALL_ROW,
            _ => y0 + WALL_IN + row as f64 * WALL_ROW,
        };
        let blocked = |row: usize| -> Vec<(f64, f64)> {
            let (top, bottom) = (row_y(row) - 4.0, row_y(row) + WALL_H + 4.0);
            desks
                .values()
                .filter(|p| p.1 - DESK_HH < bottom && p.1 + DESK_HH > top)
                .map(|p| (p.0 - DESK_HW - 6.0, p.0 + DESK_HW + 6.0))
                .collect()
        };
        let on_desk = |x: f64, w: f64, row: usize| {
            blocked(row).iter().any(|&(a, b)| x < b && a < x + w)
        };
        if items.iter().zip(&placed).any(|(it, &(x, r))| on_desk(x, it.1, r)) {
            let mut order: Vec<usize> = (0..items.len()).collect();
            order.sort_by(|&a, &b| {
                let (ka, kb) = (
                    items[a].0.unwrap_or(f64::INFINITY),
                    items[b].0.unwrap_or(f64::INFINITY),
                );
                ka.partial_cmp(&kb)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.cmp(&b))
            });
            let (left, right) = (x0 + 12.0, x1 - 12.0);
            let (mut row, mut x) = (0usize, left);
            for &i in &order {
                let w = items[i].1;
                loop {
                    while let Some(&(_, b)) = blocked(row).iter().find(|&&(a, b)| x < b && a < x + w)
                    {
                        x = b;
                    }
                    if x + w <= right || row >= 6 {
                        break;
                    }
                    row += 1;
                    x = left;
                }
                placed[i] = (x, row);
                x += w + 8.0;
            }
        }
        for (w, ((x, row), (_, width))) in rows.iter().zip(placed.into_iter().zip(items)) {
            let y = match side {
                Side::South => y1 - WALL_IN - WALL_H - row as f64 * WALL_ROW,
                _ => y0 + WALL_IN + row as f64 * WALL_ROW,
            };
            out.push(WallBox {
                name: w.name.clone(),
                kind: w.kind,
                x,
                y,
                w: width,
                h: WALL_H,
            });
        }
    }
    out
}

#[component]
pub fn Walls(plan: FloorPlan, fit: Fit, walls: Vec<WallBox>) -> Element {
    let (x0, y0) = fit.to_screen(0.0, 0.0);
    let (x1, y1) = fit.to_screen(plan.room.width as f64, plan.room.depth as f64);
    let entrance = plan.entrance.clone().map(|e| {
        let (tx, tz) = fit.to_screen(plan.table.x as f64, plan.table.z as f64);
        let (a, b, lx, ly, anchor) = match e.wall {
            Side::West => ((x0, tz - 26.0), (x0, tz + 26.0), x0 + 10.0, tz + 44.0, "start"),
            Side::East => ((x1, tz - 26.0), (x1, tz + 26.0), x1 - 10.0, tz + 44.0, "end"),
            Side::North => ((tx - 26.0, y0), (tx + 26.0, y0), tx, y0 + 70.0, "middle"),
            Side::South => ((tx - 26.0, y1), (tx + 26.0, y1), tx, y1 - 60.0, "middle"),
        };
        (e.name, a, b, lx, ly, anchor)
    });
    let side_of = |k: WallKind| match k {
        WallKind::Library => "rt-wallbox rt-wallbox-library",
        WallKind::Device => "rt-wallbox rt-wallbox-device",
    };
    rsx! {
        defs {
            pattern { id: "rt-hatch", width: "8", height: "8", pattern_units: "userSpaceOnUse", pattern_transform: "rotate(45)",
                rect { width: "8", height: "8", fill: "#1b2028" }
                line { x1: "0", y1: "0", x2: "0", y2: "8", stroke: "#6b3a44", stroke_width: "3" }
            }
        }
        rect { class: "rt-floor-rect", x: "{x0}", y: "{y0}", width: "{x1 - x0}", height: "{y1 - y0}", rx: "6" }
        for (i, b) in walls.iter().enumerate() {
            g { key: "{i}", class: side_of(b.kind),
                title { "{b.name} · {kind_word(b.kind)} along the wall" }
                rect { x: "{b.x}", y: "{b.y}", width: "{b.w}", height: "{b.h}", rx: "4" }
                text { x: "{b.x + b.w / 2.0}", y: "{b.y + b.h / 2.0 + 4.0}", text_anchor: "middle", "{b.name}" }
            }
        }
        if let Some((name, a, b, lx, ly, anchor)) = entrance {
            line { class: "rt-entrance", x1: "{a.0}", y1: "{a.1}", x2: "{b.0}", y2: "{b.1}" }
            text { class: "rt-entrance-label", x: "{lx}", y: "{ly}", text_anchor: anchor, "entrance" }
            text { class: "rt-entrance-name", x: "{lx}", y: "{ly + 15.0}", text_anchor: anchor, "{name}" }
        }
    }
}

fn kind_word(k: WallKind) -> &'static str {
    match k {
        WallKind::Library => "a library",
        WallKind::Device => "a device",
    }
}

pub fn ring_out(plan: &FloorPlan) -> f64 {
    let (cx, cz, rx, rz) = (
        plan.table.x as f64,
        plan.table.z as f64,
        plan.table.rx as f64,
        plan.table.rz as f64,
    );
    let mut out: Vec<f64> = plan
        .desks
        .iter()
        .map(|d| {
            let (dx, dz) = (d.x as f64 - cx, d.z as f64 - cz);
            let (mut lo, mut hi) = (-rx.min(rz) + 0.01, 50.0);
            for _ in 0..60 {
                let m = (lo + hi) / 2.0;
                let v = (dx / (rx + m)).powi(2) + (dz / (rz + m)).powi(2);
                if v > 1.0 { lo = m } else { hi = m }
            }
            (lo + hi) / 2.0
        })
        .collect();
    if out.is_empty() {
        return 1.0;
    }
    out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    out[out.len() / 2]
}

#[component]
pub fn Programs(plan: FloorPlan, fit: Fit, desks: HashMap<String, (f64, f64)>) -> Element {
    let out = ring_out(&plan);
    let (cx, cy) = fit.to_screen(plan.table.x as f64, plan.table.z as f64);
    let rx = (plan.table.rx as f64 + out) * fit.scale;
    let ry = (plan.table.rz as f64 + out) * fit.scale;
    let mut boxes: Vec<(f64, f64, f64, f64)> = plan
        .desks
        .iter()
        .filter_map(|d| {
            desks
                .get(&d.piece)
                .map(|&(x, y)| (x, y, DESK_HW + 6.0, DESK_HH + 6.0))
        })
        .collect();
    let sections: Vec<(usize, String, String, String, String)> = plan
        .programs
        .iter()
        .enumerate()
        .map(|(i, pr)| {
            let (from, sweep) = (pr.from as f64, fit::span(pr.from as f64, pr.to as f64));
            let band = fit::arc_path(cx, cy, rx, ry, from + 0.6, (sweep - 1.2).max(0.5));
            let words = program_words(&pr.name, &pr.started_by, &pr.runs, pr.old);
            let len = pr.name.chars().count() as f64 * 7.0 + 12.0;
            let (deg, out_px, half) = label_spot(cx, cy, rx, ry, from, sweep, len, &boxes);
            let label = fit::label_path(cx, cy, rx + out_px, ry + out_px, deg, half);
            for k in 0..=16 {
                let t = deg - half + 2.0 * half * k as f64 / 16.0;
                let (x, y) = fit::on_ellipse(cx, cy, rx + out_px, ry + out_px, t);
                boxes.push((x, y, 8.0, 4.0));
            }
            let class = if i % 2 == 0 {
                "rt-arc rt-arc-a"
            } else {
                "rt-arc rt-arc-b"
            };
            (i, band, label, words, class.to_string())
        })
        .collect();
    let ticks: Vec<((f64, f64), (f64, f64))> = plan
        .programs
        .iter()
        .map(|pr| {
            let a = fit::on_ellipse(cx, cy, rx - 16.0, ry - 16.0, pr.from as f64);
            let b = fit::on_ellipse(cx, cy, rx + 30.0, ry + 30.0, pr.from as f64);
            (a, b)
        })
        .collect();
    rsx! {
        for (i, band, label, words, class) in sections.into_iter() {
            g { key: "{i}", class: "{class}",
                title { "{words}" }
                path { class: "rt-arc-band", d: "{band}" }
                path { id: "rt-arc-label-{i}", d: "{label}", fill: "none", stroke: "none" }
                text { class: "rt-arc-name",
                    textPath { "href": "#rt-arc-label-{i}", "startOffset": "50%", "text-anchor": "middle", "{plan.programs[i].name}" }
                }
            }
        }
        if plan.programs.len() > 1 {
            for (i, (a, b)) in ticks.into_iter().enumerate() {
                line { key: "t{i}", class: "rt-arc-tick", x1: "{a.0}", y1: "{a.1}", x2: "{b.0}", y2: "{b.1}" }
            }
        }
    }
}

pub const DESK_HW: f64 = 104.0;
pub const DESK_HH: f64 = 52.0;
pub const ELSE_W: f64 = 186.0;
const ELSE_H: f64 = 58.0;
const ELSE_GAP: f64 = 14.0;
pub const EAST: f64 = ELSE_W + 30.0;

#[derive(Clone, PartialEq, Debug)]
pub struct ElseBox {
    pub name: String,
    pub address: String,
    pub x: f64,
    pub y: f64,
}

impl ElseBox {
    pub fn port(&self) -> (f64, f64) {
        (self.x, self.y + ELSE_H / 2.0)
    }
}

pub fn elsewhere_boxes(plan: &FloorPlan, f: &Fit) -> Vec<ElseBox> {
    let rows: Vec<_> = plan
        .elsewhere
        .iter()
        .filter(|e| {
            e.answered_by
                .as_ref()
                .is_none_or(|p| !plan.programs.iter().any(|q| &q.name == p))
        })
        .collect();
    let (x1, _) = f.to_screen(plan.room.width as f64, 0.0);
    let (_, cy) = f.to_screen(0.0, plan.table.z as f64);
    let total = rows.len() as f64 * (ELSE_H + ELSE_GAP) - ELSE_GAP;
    rows.iter()
        .enumerate()
        .map(|(i, e)| ElseBox {
            name: e.name.clone(),
            address: e.address.clone(),
            x: x1 + 16.0,
            y: cy - total / 2.0 + i as f64 * (ELSE_H + ELSE_GAP),
        })
        .collect()
}

pub fn arc_middles(plan: &FloorPlan, f: &Fit) -> Vec<(String, (f64, f64))> {
    let out = ring_out(plan);
    let (cx, cy) = fit::Fit::to_screen(f, plan.table.x as f64, plan.table.z as f64);
    let rx = (plan.table.rx as f64 + out) * f.scale;
    let ry = (plan.table.rz as f64 + out) * f.scale;
    plan.programs
        .iter()
        .map(|p| {
            let mid = p.from as f64 + fit::span(p.from as f64, p.to as f64) / 2.0;
            (p.name.clone(), fit::on_ellipse(cx, cy, rx, ry, mid))
        })
        .collect()
}

fn label_spot(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    from: f64,
    sweep: f64,
    len: f64,
    boxes: &[(f64, f64, f64, f64)],
) -> (f64, f64, f64) {
    let mid = from + sweep / 2.0;
    let half_at = |out: f64| ((len / 2.0) / ((rx + ry) / 2.0 + out)).to_degrees().min(170.0);
    for out in [0.0, 30.0, 52.0, 74.0, 96.0] {
        let half = half_at(out);
        let mut best: Option<(f64, f64)> = None;
        let mut a = 0.0;
        while a <= sweep {
            let deg = from + a;
            let clear = (0..=12).all(|k| {
                let t = deg - half + 2.0 * half * k as f64 / 12.0;
                let (x, y) = fit::on_ellipse(cx, cy, rx + out, ry + out, t);
                !boxes
                    .iter()
                    .any(|&(bx, by, hw, hh)| (x - bx).abs() < hw && (y - by).abs() < hh + 6.0)
            });
            if clear {
                let off = (deg - mid).abs();
                if best.is_none_or(|(_, o)| off < o) {
                    best = Some((deg, off));
                }
            }
            a += 1.0;
        }
        if let Some((deg, _)) = best {
            return (deg, out, half);
        }
    }
    (mid, 96.0, half_at(96.0))
}

fn program_words(name: &str, started_by: &str, runs: &str, old: bool) -> String {
    let old = if old { " · old" } else { "" };
    format!("{name}: started by {started_by}; runs: {runs}{old}")
}
