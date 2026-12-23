//! The lane graph's row (turn 36): the one drawing for who-did-what and the Git widget's history.
//! Lines 2 px at 55% opacity, lanes 11 px apart from 7 px, forks and merges as curves over one
//! `node_y`, a 7 px dot filled or hollow. Drawing only: it never takes the pointer or keys.

use dioxus::prelude::*;

use crate::lanegraph::{Dot, GraphRow};

const STEP: f64 = 11.0;
const FIRST: f64 = 7.0;

fn x(lane: usize) -> f64 {
    FIRST + STEP * lane as f64
}

/// The gutter width for `lanes` lanes.
pub fn width(lanes: usize) -> f64 {
    x(lanes.max(1) - 1) + FIRST + 2.0
}

#[component]
pub fn LaneGutter(row: GraphRow, lanes: usize, #[props(default = 15.0)] node_y: f64, #[props(default = Dot::Filled)] dot: Dot) -> Element {
    let w = width(lanes.max(row.width));
    let h2 = node_y * 2.0;
    let nx = x(row.lane);
    rsx! {
        div { class: "lane-gutter relative shrink-0 self-stretch pointer-events-none @max-[480px]:hidden", style: "width: {w}px",
            "data-lane": "{row.lane}", "data-lanes": "{row.width}",
            // Lanes passing straight down.
            for (l, c) in row.through.iter() {
                div { key: "t{l}", class: "lane-line absolute top-0 bottom-0 w-[2px] rounded-full", style: "left: {x(*l) - 1.0}px; background: {c}; opacity: .55" }
            }
            // Below the joins: each lane leaving the node goes on to the bottom.
            for (l, c) in row.out.iter() {
                div { key: "o{l}", class: "lane-line absolute bottom-0 w-[2px] rounded-full",
                    style: if *l == row.lane { format!("left: {}px; top: {}px; background: {c}; opacity: .55", x(*l) - 1.0, node_y) } else { format!("left: {}px; top: {}px; background: {c}; opacity: .55", x(*l) - 1.0, h2) } }
            }
            svg { class: "absolute top-0 left-0 overflow-visible", width: "{w}", height: "{h2}", view_box: "0 0 {w} {h2}",
                // Into the node from above: straight in its own lane, a curve from another.
                for (l, c) in row.into.iter() {
                    path { key: "i{l}", stroke: "{c}", stroke_width: "2", fill: "none", stroke_opacity: ".55", stroke_linecap: "round",
                        d: if *l == row.lane { format!("M{nx} 0 L{nx} {node_y}") } else { format!("M{} 0 C{} {}, {nx} {}, {nx} {node_y}", x(*l), x(*l), node_y * 0.7, node_y * 0.3) } }
                }
                // Out of the node to other lanes: a curve over one more node_y.
                for (l, c) in row.out.iter().filter(|(l, _)| *l != row.lane) {
                    path { key: "f{l}", stroke: "{c}", stroke_width: "2", fill: "none", stroke_opacity: ".55", stroke_linecap: "round",
                        d: format!("M{nx} {node_y} C{nx} {}, {} {}, {} {h2}", node_y * 1.7, x(*l), node_y * 1.3, x(*l)) }
                }
                if !row.gap {
                    match dot {
                        Dot::Filled => rsx! { circle { class: "lane-dot", cx: "{nx}", cy: "{node_y}", r: "3.5", fill: "{row.colour}" } },
                        Dot::Hollow => rsx! { circle { class: "lane-dot lane-dot-hollow", cx: "{nx}", cy: "{node_y}", r: "3.2", fill: "var(--color-bg)", stroke: "{row.colour}", stroke_width: "2" } },
                        _ => rsx! {},
                    }
                }
            }
        }
    }
}
