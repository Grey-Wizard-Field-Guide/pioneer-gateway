//! Desk and block inspector views in the floor plan side panel.

use dioxus::prelude::*;
use feat_roundtable::{
    doc::{BlockRow, DeskRow, DeskState, FloorPlan, NO_DESCRIPTION, WallKind, counts},
    nav_types::Viewpoint,
};

use super::{desk::plural, short};

#[component]
pub fn DeskDetail(
    desk: DeskRow,
    plan: FloorPlan,
    on_open: EventHandler<Viewpoint>,
    on_release: EventHandler<String>,
) -> Element {
    let (s, e) = counts(&plan, &desk.piece);
    let doors: Vec<String> = plan
        .doors
        .iter()
        .filter(|d| d.declared_by == desk.piece)
        .map(|d| {
            format!(
                "{} ({})",
                d.name,
                if d.crossings == 1 {
                    "1 crossing".into()
                } else {
                    format!("{} crossings", d.crossings)
                }
            )
        })
        .collect();
    let beside = |k: WallKind| -> Vec<String> {
        plan.walls
            .iter()
            .filter(|w| w.beside == desk.piece && w.kind == k)
            .map(|w| w.name.clone())
            .collect()
    };
    let (libs, devices) = (beside(WallKind::Library), beside(WallKind::Device));
    let walls_line = [libs.join(", "), devices.join(", ")]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let shas: Vec<&str> = desk.commits.iter().map(|c| short(c)).collect();
    let commits_line = match shas.len() {
        0 => "no commit changed its folder".to_string(),
        n if n <= 6 => format!("changed by {}: {}", plural_commits(n), shas.join(", ")),
        n => format!("changed by {}: {}, ...", plural_commits(n), shas[..6].join(", ")),
    };
    let name_of = |piece: &str| {
        plan.desks
            .iter()
            .find(|d| d.piece == piece)
            .map(|d| d.name.clone())
            .unwrap_or_default()
    };
    let mut shares: Vec<(String, String)> = Vec::new();
    let mut asks: Vec<(String, String)> = Vec::new();
    for l in &plan.links {
        if l.between_programs() {
            if l.from == desk.piece {
                asks.push((
                    l.name.clone(),
                    format!(
                        "{} · at {} · {}",
                        l.to.trim_start_matches("elsewhere:"),
                        l.made,
                        l.words
                    ),
                ));
            }
        } else if l.from == desk.piece {
            shares.push((
                l.name.clone(),
                format!("made here ({}) · {}: {}", l.made, name_of(&l.to), l.words),
            ));
        } else if l.to == desk.piece {
            shares.push((
                l.name.clone(),
                format!(
                    "made in {} ({}) · here: {}",
                    name_of(&l.from),
                    l.made,
                    l.words
                ),
            ));
        }
    }
    let piece = desk.piece.clone();
    rsx! {
        div { class: "rt-detail",
            p { class: "rt-label", if desk.broken.is_some() { "A BROKEN DESK" } else { "THE DESK" } }
            div { class: "rt-detail-head",
                h3 { class: "rt-detail-name", "{desk.name}" }
                code { class: "rt-detail-id", "{desk.piece}" }
            }
            p { class: if desk.description == NO_DESCRIPTION { "rt-detail-about mdb-empty" } else { "rt-detail-about" }, "{desk.description}" }
            match &desk.broken {
                Some(why) => rsx! {
                    p { class: "rt-detail-broken",
                        span { class: "rt-broken-word", "broken" }
                        " · {why}"
                    }
                    p { class: "mdb-empty", "Nothing of it is on the maps, so it has no floor ring and shares nothing on the table." }
                },
                None => rsx! {
                    p { class: "rt-detail-state",
                        span { class: "mdb-dot mdb-dot-{desk.state.word()}" }
                        " {desk.state.word()}"
                        if desk.why.is_empty() && desk.state == DeskState::Idle {
                            " · nothing waits for you here"
                        }
                    }
                    if !desk.why.is_empty() {
                        ul { class: "rt-detail-why",
                            for (i, w) in desk.why.iter().enumerate() {
                                li { key: "{i}", "{w}" }
                            }
                        }
                    }
                },
            }
            if !shares.is_empty() {
                p { class: "rt-label", "SHARES WITH OTHER DESKS" }
                ul { class: "rt-detail-links",
                    for (i, (n, w)) in shares.iter().enumerate() {
                        li { key: "s{i}", b { "{n}" } " · {w}" }
                    }
                }
            }
            if !asks.is_empty() {
                p { class: "rt-label", "ASKS OTHER PROGRAMS" }
                ul { class: "rt-detail-links",
                    for (i, (n, w)) in asks.iter().enumerate() {
                        li { key: "a{i}", code { "{n}" } " · {w}" }
                    }
                }
            }
            p { class: "rt-label", "WHAT IT HOLDS" }
            ul { class: "rt-detail-holds",
                li { "the folder " code { "{desk.folder}" } }
                if desk.broken.is_none() {
                    li { "{plural(s, \"block\")} from System view · {plural(e, \"block\")} from Entity view" }
                }
                li { "sits in section " b { "{desk.program}" } }
                for (i, d) in doors.iter().enumerate() {
                    li { key: "d{i}", "declares the door " b { "{d}" } }
                }
                if !walls_line.is_empty() {
                    li { "beside it on the walls: {walls_line}" }
                }
                li { "{commits_line}" }
            }
            p { class: "rt-label", "OPEN THIS DESK IN" }
            div { class: "rt-detail-open",
                if desk.broken.is_none() {
                    for vp in [Viewpoint::SystemView, Viewpoint::EntityView, Viewpoint::Grid] {
                        button {
                            key: "{vp:?}",
                            class: "mdb-btn rt-open-in",
                            title: "{vp.label()}, {desk.name}'s pieces lit and the rest dimmed",
                            onclick: move |_| on_open.call(vp),
                            "{vp.label()}"
                        }
                    }
                }
                button {
                    class: "mdb-btn rt-open-in",
                    title: "only the commits that changed {desk.folder}",
                    onclick: move |_| on_open.call(Viewpoint::History),
                    "History"
                }
            }
            if desk.by_hand {
                p { class: "rt-label", "PLACED BY HAND" }
                button {
                    class: "mdb-btn rt-release",
                    onclick: move |_| on_release.call(piece.clone()),
                    "let the layout place it"
                }
                p { class: "mdb-empty rt-detail-small", "Puts it back in its seat at the table; no other desk moves." }
            }
        }
    }
}

fn plural_commits(n: usize) -> String {
    if n == 1 {
        "1 commit".into()
    } else {
        format!("{n} commits")
    }
}

#[component]
pub fn BlockDetail(
    block: BlockRow,
    plan: FloorPlan,
    on_open: EventHandler<Viewpoint>,
) -> Element {
    let desk = plan
        .desks
        .iter()
        .find(|d| block.near.first() == Some(&d.piece))
        .map(|d| d.name.clone())
        .unwrap_or_default();
    let (view, viewpoint) = if block.view == "entities" {
        ("Entity view", Viewpoint::EntityView)
    } else {
        ("System view", Viewpoint::SystemView)
    };
    let end = |piece: &str| -> String {
        if let Some(w) = piece.strip_prefix("wall:") {
            return w.to_string();
        }
        if let Some(b) = plan.blocks.iter().find(|b| b.piece == piece) {
            let of = plan
                .desks
                .iter()
                .find(|d| b.near.first() == Some(&d.piece))
                .map(|d| d.name.clone())
                .unwrap_or_default();
            return format!("{} ({of})", b.name);
        }
        plan.desks
            .iter()
            .find(|d| d.piece == piece)
            .map(|d| format!("desk {}", d.name))
            .unwrap_or_else(|| piece.to_string())
    };
    let mut reaches: Vec<String> = Vec::new();
    for c in &plan.connections {
        let through = c
            .door
            .as_deref()
            .map(|d| format!(" through the door {d}"))
            .unwrap_or_default();
        let line = if c.from == block.piece {
            format!("{} -> {}{through}", c.name, end(&c.to))
        } else if c.to == block.piece {
            format!("{} <- {}{through}", c.name, end(&c.from))
        } else {
            continue;
        };
        if !reaches.contains(&line) {
            reaches.push(line);
        }
    }
    let own = block.items.len();
    rsx! {
        div { class: "rt-detail rt-detail-block",
            p { class: "rt-label", "A BLOCK · A GROUP OF THE {view.to_uppercase()}" }
            div { class: "rt-detail-head",
                h3 { class: "rt-detail-name", "{block.name}" }
            }
            p { class: "rt-detail-about", "{plural(block.count as usize, \"item\")} of {desk}, as the {view} groups them" }
            p { class: "rt-label", "IN THIS BOX" }
            ul { class: "rt-detail-items",
                for (i, it) in block.items.iter().enumerate() {
                    li { key: "i{i}", title: "{it.piece}", "{it.name}" }
                }
            }
            if own == 0 {
                p { class: "mdb-empty rt-detail-small", "Nothing of {desk}'s in this box itself; its items are in the boxes below." }
            }
            for (k, inner) in block.inner.iter().enumerate() {
                div { key: "h{k}",
                    p { class: "rt-label rt-detail-inner", "BELOW IT: {inner.name} · {inner.items.len()}" }
                    ul { class: "rt-detail-items",
                        for (i, it) in inner.items.iter().enumerate() {
                            li { key: "i{i}", title: "{it.piece}", "{it.name}" }
                        }
                    }
                }
            }
            if !reaches.is_empty() {
                p { class: "rt-label", "CONNECTIONS" }
                ul { class: "rt-detail-links",
                    for (i, r) in reaches.iter().enumerate() {
                        li { key: "c{i}", "{r}" }
                    }
                }
            }
            p { class: "rt-label", "OPEN IT IN" }
            div { class: "rt-detail-open",
                button { class: "mdb-btn", onclick: move |_| on_open.call(viewpoint), "{view}" }
            }
            p { class: "mdb-empty rt-detail-small", "The {view} draws this box as \"{block.name}\", with these items in it." }
        }
    }
}
