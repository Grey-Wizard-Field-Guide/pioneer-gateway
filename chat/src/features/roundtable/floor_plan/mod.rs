//! Floor plan viewpoint: live 2D Round Table room, draggable desks, routed blocks, doors,
//! walls, and read-only center plaque.

pub mod center_plaque;
pub mod desk;
pub mod detail;
pub mod key;
pub mod room;
pub mod table;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::*;
use feat_roundtable::{
    doc::{self, FloorPlan},
    fit,
    nav_types::{DeskFilter, ViewPlace, Viewpoint},
};

use super::{
    api,
    state::{Feed, RoomChanged},
};
use center_plaque::CenterPlaque;
use desk::DeskView;
use detail::{BlockDetail, DeskDetail};
use key::Key;
use room::{Programs, Walls};
use table::TableTop;

const DRAG_FROM: f64 = 4.0;

#[component]
pub fn RoundTableFloorPlan(
    project: String,
    repo: Option<String>,
    commit: Option<String>,
    open: Callback<Viewpoint>,
    place: Signal<ViewPlace>,
    open_desk: Callback<(Viewpoint, DeskFilter)>,
) -> Element {
    let feed = use_context::<Feed>();
    let Some(repo) = repo else {
        return rsx! { p { class: "mdb-empty mdb-view-note", "No repository is indexed for this project yet." } };
    };
    if commit.is_none() {
        let known = feed
            .open
            .read()
            .get(&project)
            .and_then(|p| p.repos.iter().find(|r| r.name == repo).cloned());
        if let Some(r) = known
            && r.maps.is_empty()
            && r.job.as_ref().is_none_or(|j| j.state != "running")
        {
            return rsx! { p { class: "mdb-empty mdb-view-note", "No maps yet for this repository." } };
        }
    }
    if commit.as_ref().is_some_and(|c| c.len() < 40) {
        return rsx! { p { class: "mdb-empty mdb-view-note", "Loading commit details..." } };
    }
    let key = format!("{}|{}|{}", project, repo, commit.clone().unwrap_or_default());
    rsx! {
        for k in std::iter::once(key) {
            Room {
                key: "{k}",
                project: project.clone(),
                repo: repo.clone(),
                commit: commit.clone(),
                open,
                place,
                open_desk,
            }
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
struct Drag {
    piece: String,
    start: (f64, f64),
    from: (f32, f32),
    now: (f32, f32),
    moved: bool,
}

#[component]
fn Room(
    project: String,
    repo: String,
    commit: Option<String>,
    open: Callback<Viewpoint>,
    place: Signal<ViewPlace>,
    open_desk: Callback<(Viewpoint, DeskFilter)>,
) -> Element {
    let room_changed = use_context::<RoomChanged>().0;
    let mut plan = use_signal(|| None::<Result<FloorPlan, String>>);
    let mut said = use_signal(|| None::<String>);
    let mut selected = use_signal(|| place.peek().selected.clone());
    {
        let mut place = place;
        use_effect(move || {
            let sel = selected.read().clone();
            if place.peek().selected != sel {
                place.with_mut(|p| p.selected = sel);
            }
        });
    }
    let mut drag = use_signal(|| None::<Drag>);
    let mut sent = use_signal(HashMap::<String, (f32, f32)>::new);
    let mut size = use_signal(|| (0.0f64, 0.0f64));
    let seq = use_hook(|| Rc::new(Cell::new(0u64)));

    let (p2, r2) = (project.clone(), repo.clone());
    let last = use_hook(|| Rc::new(Cell::new(0u64)));
    let nudged = use_memo(move || {
        let (n, slug, of) = room_changed.read().clone();
        if RoomChanged::names(&slug, &of, &p2, &r2) {
            last.set(n);
        }
        last.get()
    });

    {
        let (project, repo, commit, seq) = (project.clone(), repo.clone(), commit.clone(), seq.clone());
        use_effect(move || {
            let _ = nudged.read();
            let n = seq.get() + 1;
            seq.set(n);
            let (project, repo, commit, seq) =
                (project.clone(), repo.clone(), commit.clone(), seq.clone());
            spawn(async move {
                let got = api::fetch_room(&project, &repo, commit.as_deref()).await;
                if seq.get() != n {
                    return;
                }
                match got {
                    Ok(p) => {
                        if plan.peek().as_ref().and_then(|r| r.as_ref().ok()) != Some(&p) {
                            plan.set(Some(Ok(p)));
                        }
                        if said.peek().is_some() {
                            said.set(None);
                        }
                    }
                    Err(e) if matches!(&*plan.peek(), Some(Ok(_))) => {
                        said.set(Some(e.display_line()));
                    }
                    Err(e) => plan.set(Some(Err(e.display_line()))),
                }
            });
        });
    }

    let current = plan.read().clone();
    let p = match current {
        None => return rsx! { p { class: "mdb-empty mdb-view-note", "Loading floor plan..." } },
        Some(Err(e)) => return rsx! { p { class: "mdb-empty mdb-view-note", "Floor plan unavailable: {e}" } },
        Some(Ok(p)) => p,
    };

    let (w, h) = *size.read();
    let beside = !room::elsewhere_boxes(&p, &fit::fit(&p.room, 1.0, 1.0)).is_empty();
    let east = if beside { room::EAST } else { 0.0 };
    let places: Vec<(f32, f32)> = p.desks.iter().map(|d| (d.x, d.z)).collect();
    let f = fit::fit_with(
        &p.room,
        &places,
        room::DESK_HW,
        room::DESK_HH,
        (w - east).max(1.0),
        h.max(1.0),
    );
    let mut at: HashMap<String, (f64, f64)> = HashMap::new();
    for d in &p.desks {
        let (x, z) = match (&*drag.read(), sent.read().get(&d.piece)) {
            (Some(g), _) if g.piece == d.piece && g.moved => g.now,
            (_, Some(s)) => *s,
            _ => (d.x, d.z),
        };
        at.insert(d.piece.clone(), f.to_screen(x as f64, z as f64));
    }
    let walls = room::wall_boxes(&p, &f, &at);
    let boxes = room::elsewhere_boxes(&p, &f);
    let mut ends: HashMap<String, (f64, f64)> =
        boxes.iter().map(|b| (b.name.clone(), b.port())).collect();
    let arcs = room::arc_middles(&p, &f);
    for e in &p.elsewhere {
        if let Some((_, pt)) = e
            .answered_by
            .as_ref()
            .and_then(|a| arcs.iter().find(|(n, _)| n == a))
        {
            ends.insert(e.name.clone(), *pt);
        }
    }
    let loops = loops(&p);
    let (mx, my) = f.to_screen(p.table.x as f64, p.table.z as f64);
    let (mw, md) = p
        .table
        .middle
        .map(|m| (m.width as f64, m.depth as f64))
        .unwrap_or((4.4, 1.8));
    let (middle_w, middle_h) = (mw * f.scale, md * f.scale);
    let letter = table::name_size(f.scale);
    let middle = (
        mx - middle_w / 2.0,
        my - middle_h / 2.0,
        mx + middle_w / 2.0,
        my + middle_h / 2.0,
    );
    let mut taken = vec![middle];
    taken.extend(boxes.iter().map(|b| (b.x, b.y, b.x + room::ELSE_W, b.y + 58.0)));
    taken.extend(walls.iter().map(|b| (b.x, b.y, b.x + b.w, b.y + b.h)));
    let chosen = selected
        .read()
        .clone()
        .and_then(|s| p.desks.iter().find(|d| d.piece == s).cloned());
    let chosen_block = selected
        .read()
        .clone()
        .and_then(|s| p.blocks.iter().find(|b| b.piece == s).cloned());
    let dragging = drag
        .read()
        .as_ref()
        .filter(|g| g.moved)
        .map(|g| g.piece.clone());

    let (pp, rr) = (project.clone(), repo.clone());
    let at_head = commit.is_none();
    let let_go_of = move |piece: String| {
        let (pp, rr, cm) = (pp.clone(), rr.clone(), commit.clone());
        spawn(async move {
            match api::let_go_desk(&pp, &rr, &piece).await {
                Ok(head) => {
                    if cm.is_none() {
                        plan.set(Some(Ok(head)));
                    } else if let Ok(then) = api::fetch_room(&pp, &rr, cm.as_deref()).await {
                        plan.set(Some(Ok(then)));
                    }
                    said.set(None);
                }
                Err(e) => said.set(Some(format!("let go: {}", e.display_line()))),
            }
        });
    };
    let mut place_at = {
        let (pp, rr) = (project.clone(), repo.clone());
        move |piece: String, x: f32, z: f32, yaw: f32| {
            let (pp, rr) = (pp.clone(), rr.clone());
            sent.with_mut(|s| {
                s.insert(piece.clone(), (x, z));
            });
            spawn(async move {
                match api::place_desk(&pp, &rr, &piece, x, z, yaw).await {
                    Ok(head) => {
                        if at_head {
                            plan.set(Some(Ok(head)));
                        } else {
                            let cm = plan
                                .peek()
                                .as_ref()
                                .and_then(|r| r.as_ref().ok())
                                .map(|p| p.commit.clone());
                            if let Ok(then) = api::fetch_room(&pp, &rr, cm.as_deref()).await {
                                plan.set(Some(Ok(then)));
                            }
                        }
                        said.set(None);
                    }
                    Err(e) => said.set(Some(format!("{piece}: {}", e.display_line()))),
                }
                sent.with_mut(|s| {
                    s.remove(&piece);
                });
            });
        }
    };

    let (room_w, room_d) = (p.room.width, p.room.depth);
    let scale = f.scale;
    let on_move = move |e: PointerEvent| {
        let Some(mut g) = drag.peek().clone() else {
            return;
        };
        let c = e.client_coordinates();
        let (dx, dy) = (c.x - g.start.0, c.y - g.start.1);
        if !g.moved && dx.hypot(dy) < DRAG_FROM {
            return;
        }
        g.moved = true;
        let x = (g.from.0 as f64 + dx / scale).clamp(0.0, room_w as f64) as f32;
        let z = (g.from.1 as f64 + dy / scale).clamp(0.0, room_d as f64) as f32;
        g.now = (x, z);
        drag.set(Some(g));
    };
    let desks_for_up = p.desks.clone();
    let on_up = move |_e: PointerEvent| {
        let Some(g) = drag.peek().clone() else {
            return;
        };
        drag.set(None);
        if g.moved {
            let yaw = desks_for_up
                .iter()
                .find(|d| d.piece == g.piece)
                .map(|d| d.yaw)
                .unwrap_or(0.0);
            place_at(g.piece.clone(), g.now.0, g.now.1, yaw);
            selected.set(Some(g.piece));
        } else {
            let same = selected.peek().as_deref() == Some(g.piece.as_str());
            selected.set(if same { None } else { Some(g.piece) });
        }
    };

    let on_table = format!(
        "{} on the table",
        desk::plural(p.blocks.len(), "block")
    );
    let doors = desk::plural(table::crossed_doors(&p).len(), "door");
    let asks = desk::plural(
        p.links.iter().filter(|l| l.between_programs()).count(),
        "request",
    );
    let names_twice: Vec<String> = {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for d in &p.desks {
            *seen.entry(d.name.as_str()).or_default() += 1;
        }
        seen.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(k, _)| k.to_string())
            .collect()
    };

    rsx! {
        div { class: "rt",
            div {
                class: if dragging.is_some() { "rt-floor rt-floor-dragging" } else { "rt-floor" },
                onresize: move |e: Event<ResizeData>| {
                    if let Ok(s) = e.get_content_box_size()
                        && *size.peek() != (s.width, s.height)
                    {
                        size.set((s.width, s.height));
                    }
                },
                onpointermove: on_move,
                onpointerup: on_up,
                onpointercancel: move |_| drag.set(None),
                if w > 0.0 {
                    svg {
                        class: "rt-svg",
                        width: "{w}",
                        height: "{h}",
                        onclick: move |_| {
                            if drag.peek().is_none() {
                                selected.set(None);
                            }
                        },
                        Walls { plan: p.clone(), fit: f, walls: walls.clone() }
                        Programs { plan: p.clone(), fit: f, desks: at.clone() }
                        TableTop {
                            plan: p.clone(),
                            fit: f,
                            desks: at.clone(),
                            ends: ends.clone(),
                            taken: taken.clone(),
                            middle,
                            walls: walls.clone(),
                            selected: selected.read().clone(),
                            on_select: move |piece: String| {
                                let same = selected.peek().as_deref() == Some(piece.as_str());
                                selected.set(if same { None } else { Some(piece) });
                            },
                        }
                    }
                    for d in p.desks.iter() {
                        DeskView {
                            key: "{d.piece}",
                            desk: d.clone(),
                            at: at.get(&d.piece).copied().unwrap_or_default(),
                            with_folder: names_twice.contains(&d.name),
                            selected: chosen.as_ref().is_some_and(|c| c.piece == d.piece),
                            dragging: dragging.as_deref() == Some(d.piece.as_str()),
                            on_grab: move |(piece, x, y, from): (String, f64, f64, (f32, f32))| {
                                drag.set(Some(Drag {
                                    piece,
                                    start: (x, y),
                                    from,
                                    now: from,
                                    moved: false,
                                }));
                            },
                        }
                    }
                    for b in boxes.iter() {
                        div {
                            key: "{b.name}",
                            class: "rt-else",
                            style: "left: {b.x:.1}px; top: {b.y:.1}px; width: {room::ELSE_W}px;",
                            title: "another program answers here",
                            div { class: "rt-else-address", "{b.address}" }
                            div { class: "rt-else-who", "who answers: not read" }
                        }
                    }
                    div {
                        class: "rt-middle",
                        style: "left: {mx:.1}px; top: {my:.1}px; width: {middle_w:.1}px; height: {middle_h:.1}px; font-size: {letter:.2}px;",
                        for (i, l) in loops.iter().enumerate() {
                            p { key: "{i}", class: "rt-loop", "{l}" }
                        }
                        CenterPlaque { run: p.run.clone() }
                    }
                }
            }
            div { class: "rt-side",
                div { class: "rt-side-main",
                    if !p.head {
                        p { class: "rt-side-note", "This is the room at {short(&p.commit)}. Desk states show at head; here every desk is idle." }
                    }
                    if let Some(e) = said() {
                        p { class: "rt-side-said", role: "status", "{e}" }
                    }
                    match (chosen, chosen_block) {
                        (_, Some(b)) => rsx! {
                            BlockDetail { block: b, plan: p.clone(), on_open: move |v| open.call(v) }
                        },
                        (Some(d), None) => {
                            let filter = doc::filter_of(&d);
                            rsx! {
                                DeskDetail {
                                    desk: d,
                                    plan: p.clone(),
                                    on_open: move |v| open_desk.call((v, filter.clone())),
                                    on_release: let_go_of,
                                }
                            }
                        }
                        (None, None) => rsx! {
                            div { class: "rt-side-hint",
                                p { class: "rt-label", "THE ROOM" }
                                p { "{desk::plural(p.desks.len(), \"desk\")} · {on_table} · {doors} crossed · {asks} to other programs · {p.walls.len()} along the walls" }
                                p { class: "mdb-empty", "Select a block for its items; select a desk for what it holds, shares, and asks. Drag a desk to move it." }
                            }
                        },
                    }
                }
                Key { plan: p.clone(), boxes_beside: beside }
            }
        }
    }
}

pub fn loops(plan: &FloorPlan) -> Vec<String> {
    plan.programs
        .iter()
        .filter(|pr| {
            pr.runs != "not known"
                && plan
                    .desks
                    .iter()
                    .any(|d| d.broken.is_none() && d.program == pr.name)
        })
        .map(|pr| {
            if pr.runs.starts_with("runs ") {
                format!("{} {}", pr.name, pr.runs)
            } else {
                format!("{} runs in the {}", pr.name, pr.runs)
            }
        })
        .collect()
}

pub(crate) fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

pub(crate) fn capture(e: &PointerEvent) {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::JsCast;
        if let Some(pe) = e.data().downcast::<web_sys::PointerEvent>()
            && let Some(el) = pe
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = el.set_pointer_capture(pe.pointer_id());
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = e;
    }
}
