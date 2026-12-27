//! Floor plan legend listing every mark drawn in the active room.

use dioxus::prelude::*;
use feat_roundtable::doc::{BlockKind, FloorPlan, WallKind};

use super::table::{crossed_doors, resource_colours};

pub fn key_rows(plan: &FloorPlan, boxes_beside: bool) -> Vec<(String, String)> {
    let mut out: Vec<(&str, &str)> = vec![
        ("idle", "idle: nothing waits for you"),
        ("working", "working: a generate is running"),
        ("waiting", "waiting: something on it needs a look (select it)"),
        ("blocked", "blocked: the last generate failed"),
    ];
    if plan.desks.iter().any(|d| d.broken.is_some()) {
        out.push(("broken", "broken: code the map cannot read yet"));
    }
    if plan.desks.iter().any(|d| d.by_hand) {
        out.push(("pin", "moved by hand: stays where you put it"));
    }
    out.push(("facing", "the side of a desk that faces the table"));
    let mut out: Vec<(String, String)> = out
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    let mut add = |m: &str, w: &str| out.push((m.to_string(), w.to_string()));
    if plan.blocks.iter().any(|b| b.kind == BlockKind::System) {
        add(
            "system",
            "a block: one of the System view's group boxes for the desk in front of it, with how many items it holds",
        );
    }
    if plan.blocks.iter().any(|b| b.kind == BlockKind::Entity) {
        add(
            "entity",
            "a block from the Entity view: an entity's box for its desk, and how many items it holds",
        );
    }
    if !plan.ties.is_empty() {
        add("tie", "faint: a block's system spawns or writes an entity of another block");
    }
    let colours = resource_colours(plan);
    for (_, name, colour) in colours.iter().take(6) {
        add(
            &format!("conn:{colour}"),
            &format!("a connection: a block holding code that reaches for {name}"),
        );
    }
    if colours.len() > 6 {
        add(
            "conn:#8d97a5",
            &format!("and {} more resources, each its own colour", colours.len() - 6),
        );
    }
    if !crossed_doors(plan).is_empty() {
        add("door", "a door, declared in the code: the connections that cross it, and its crossings");
    }
    if plan.links.iter().any(|l| !l.between_programs()) {
        add("desks", "two desks share things: one line per pair, how many and the most crossed by name");
    }
    if plan.links.iter().any(|l| l.between_programs()) {
        add("programs", "a desk's requests to another program's address: one line, how many");
    }
    if boxes_beside {
        add("elsewhere", "where another program answers; who answers is not read yet");
    }
    if !plan.programs.is_empty() {
        add("section", "a section of the ring: one per program, desks sit in theirs");
    }
    if plan.walls.iter().any(|w| w.kind == WallKind::Library) {
        add("library", "top wall: a library our code calls");
    }
    if plan.walls.iter().any(|w| w.kind == WallKind::Device) {
        add("device", "bottom wall: a device it reads or draws to");
    }
    if plan.entrance.is_some() {
        add("entrance", "the entrance: what starts it");
    }
    drop(add);
    out
}

#[component]
pub fn Key(plan: FloorPlan, boxes_beside: bool) -> Element {
    let rows = key_rows(&plan, boxes_beside);
    rsx! {
        div { class: "rt-key",
            p { class: "rt-label", "KEY" }
            for (i, (mark, words)) in rows.into_iter().enumerate() {
                div { key: "{i}", class: "rt-key-row",
                    svg { class: "rt-key-swatch", width: "34", height: "18", view_box: "0 0 34 18",
                        Swatch { mark: mark.clone() }
                    }
                    span { "{words}" }
                }
            }
            p { class: "rt-key-more",
                "Every block keeps its place from one generate to the next. The blocks match the System view and Entity view boxes."
            }
        }
    }
}

#[component]
fn Swatch(mark: String) -> Element {
    if let Some(colour) = mark.strip_prefix("conn:") {
        return rsx! { line { class: "rt-conn", x1: "2", y1: "9", x2: "32", y2: "9", stroke: "{colour}" } };
    }
    match mark.as_str() {
        "idle" | "working" | "waiting" | "blocked" => rsx! {
            rect { class: "rt-key-ring rt-key-ring-{mark}", x: "3", y: "2", width: "28", height: "14", rx: "4" }
        },
        "broken" => rsx! {
            rect { class: "rt-key-broken", x: "3", y: "2", width: "28", height: "14", rx: "3", fill: "url(#rt-hatch)" }
        },
        "system" => rsx! { rect { class: "rt-block-system", x: "12", y: "4", width: "10", height: "10", rx: "2" } },
        "entity" => rsx! { circle { class: "rt-block-entity", cx: "17", cy: "9", r: "5" } },
        "tie" => rsx! { line { class: "rt-tie", x1: "2", y1: "9", x2: "32", y2: "9" } },
        "door" => rsx! { g { class: "rt-door", rect { x: "2", y: "2", width: "30", height: "14", rx: "7" } } },
        "pin" => rsx! { text { class: "rt-key-text", x: "17", y: "13", text_anchor: "middle", "◉" } },
        "facing" => rsx! {
            rect { class: "rt-key-ring rt-key-ring-idle", x: "3", y: "1", width: "28", height: "12", rx: "4" }
            circle { class: "rt-key-facing", cx: "17", cy: "13", r: "3" }
        },
        "desks" => rsx! {
            line { class: "rt-link rt-link-desks", x1: "6", y1: "9", x2: "32", y2: "9" }
            circle { class: "rt-link-dot", cx: "6", cy: "9", r: "3.5" }
        },
        "programs" => rsx! { line { class: "rt-link rt-link-programs", x1: "2", y1: "9", x2: "32", y2: "9" } },
        "elsewhere" => rsx! { rect { class: "rt-key-else", x: "3", y: "2", width: "28", height: "14", rx: "3" } },
        "section" => rsx! { rect { class: "rt-key-section", x: "1", y: "4", width: "32", height: "10" } },
        "library" => rsx! { g { class: "rt-wallbox rt-wallbox-library", rect { x: "3", y: "3", width: "28", height: "12", rx: "3" } } },
        "device" => rsx! { g { class: "rt-wallbox rt-wallbox-device", rect { x: "3", y: "3", width: "28", height: "12", rx: "3" } } },
        "entrance" => rsx! { line { class: "rt-entrance", x1: "17", y1: "2", x2: "17", y2: "16" } },
        _ => rsx! {},
    }
}
