//! Desk box rendered around the Round Table ellipse with drag-to-place interaction.

use dioxus::prelude::*;
use feat_roundtable::doc::{DeskRow, NO_DESCRIPTION, ring_class};

#[component]
pub fn DeskView(
    desk: DeskRow,
    at: (f64, f64),
    with_folder: bool,
    selected: bool,
    dragging: bool,
    on_grab: EventHandler<(String, f64, f64, (f32, f32))>,
) -> Element {
    let mut class = format!("rt-desk {}", ring_class(&desk));
    if selected {
        class.push_str(" rt-desk-selected");
    }
    if dragging {
        class.push_str(" rt-desk-dragging");
    }
    let (fx, fy) = facing(desk.yaw as f64, 86.0, 38.0);
    let piece = desk.piece.clone();
    let from = (desk.x, desk.z);
    let title = match &desk.broken {
        Some(why) => format!("{} · broken: {why}", desk.name),
        None => format!(
            "{}: {} · {} · drag to move it",
            desk.name,
            desk.description,
            desk.state.word()
        ),
    };
    rsx! {
        div {
            class: "{class}",
            style: "left: {at.0:.1}px; top: {at.1:.1}px;",
            title: "{title}",
            "data-desk-piece": "{desk.piece}",
            onpointerdown: move |e: PointerEvent| {
                e.prevent_default();
                e.stop_propagation();
                super::capture(&e);
                let c = e.client_coordinates();
                on_grab.call((piece.clone(), c.x, c.y, from));
            },
            if desk.broken.is_none() {
                span { class: "rt-desk-facing", style: "left: calc(50% + {fx:.1}px); top: calc(50% + {fy:.1}px);" }
            }
            div { class: "rt-desk-box",
                if desk.by_hand {
                    span { class: "rt-desk-pin", title: "moved by hand: the layout leaves it where you put it", "◉" }
                }
                div { class: "rt-desk-name", "{desk.name}" }
                if with_folder {
                    div { class: "rt-desk-folder", "{desk.folder}" }
                }
                match &desk.broken {
                    Some(why) => rsx! {
                        div { class: "rt-desk-broken-word", "broken" }
                        div { class: "rt-desk-reason", "{why}" }
                    },
                    None => rsx! {
                        div { class: if desk.description == NO_DESCRIPTION { "rt-desk-about rt-desk-about-none" } else { "rt-desk-about" },
                            "{desk.description}"
                        }
                        div { class: "rt-desk-state",
                            span { class: "mdb-dot mdb-dot-{desk.state.word()}" }
                            "{desk.state.word()}"
                        }
                    },
                }
            }
        }
    }
}

pub(crate) fn facing(yaw: f64, hw: f64, hh: f64) -> (f64, f64) {
    let (sx, sy) = (yaw.to_radians().sin(), -yaw.to_radians().cos());
    let t = (hw / sx.abs().max(1e-9)).min(hh / sy.abs().max(1e-9));
    (sx * t, sy * t)
}

pub(crate) fn plural(n: usize, one: &str) -> String {
    match (n, one) {
        (1, _) => format!("1 {one}"),
        (_, "entity") => format!("{n} entities"),
        _ => format!("{n} {one}s"),
    }
}
