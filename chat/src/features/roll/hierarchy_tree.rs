//! Pure Agent Hierarchy Tree (`Owner -> Primary Agent (Digital Twin) -> Supervisors ->
//! Subordinates`), on-demand Inspector Drawer, persistent Rollable `Team Management` Drawer
//! (`Chat | Manual` shared draft), Drag-to-Reparent confirmation, collapsible `Unplaced agents`
//! pill, and digest-pinned Full-Diff Proposal Approval Card.
//!
//! Strictly gated under `agent-teams-preview` (`FlagTier::Prototype`).

use std::collections::{BTreeMap, HashSet};

use dioxus::prelude::*;

use super::RollUiCtx;
use super::api::{self, ApiError, short_folder_name};
use super::hierarchy_api::{
    self, HierarchyAgentDto, HierarchyProposalDto, HierarchyProposalOpDto, HierarchySnapshotDto,
    ReportsToDto, RosterCardOpRowDto, RosterProposalDto,
};

const MIN_TREE_SCALE: f64 = 0.12;
const MAX_TREE_SCALE: f64 = 2.0;
const FIT_PAD_X: f64 = 36.0;
const FIT_PAD_TOP: f64 = 28.0;
const FIT_PAD_BOTTOM: f64 = 72.0;

/// Compute `(scale, pan_x, pan_y)` that fits a tree of unscaled layout size `(tree_w, tree_h)`
/// cleanly inside a viewport of size `(stage_w, stage_h)` with comfortable margins so bottom
/// floating pills never overlap nodes.
fn compute_fit_viewport(stage_w: f64, stage_h: f64, tree_w: f64, tree_h: f64) -> (f64, f64, f64) {
    if stage_w <= 1.0 || stage_h <= 1.0 || tree_w <= 1.0 || tree_h <= 1.0 {
        return (1.0, 0.0, 16.0);
    }
    let avail_w = (stage_w - FIT_PAD_X * 2.0).max(160.0);
    let avail_h = (stage_h - FIT_PAD_TOP - FIT_PAD_BOTTOM).max(140.0);
    let next_s = (avail_w / tree_w).min(avail_h / tree_h).clamp(MIN_TREE_SCALE, 1.0);
    let next_x = (stage_w - tree_w * next_s) / 2.0;
    let next_y = FIT_PAD_TOP + ((avail_h - tree_h * next_s) / 2.0).max(0.0);
    (next_s, next_x, next_y)
}

/// Scale around viewport-local anchor `(anchor_x, anchor_y)` while keeping the exact world point
/// underneath the cursor stationary (Figma / Blender node-graph invariant).
fn compute_scale_at(
    old_scale: f64,
    old_pan_x: f64,
    old_pan_y: f64,
    target_scale: f64,
    anchor_x: f64,
    anchor_y: f64,
) -> (f64, f64, f64) {
    let next_s = target_scale.clamp(MIN_TREE_SCALE, MAX_TREE_SCALE);
    if (next_s - old_scale).abs() < 1e-6 || old_scale <= 1e-6 {
        return (old_scale, old_pan_x, old_pan_y);
    }
    let ratio = next_s / old_scale;
    let next_x = anchor_x - (anchor_x - old_pan_x) * ratio;
    let next_y = anchor_y - (anchor_y - old_pan_y) * ratio;
    (next_s, next_x, next_y)
}

/// Center the root (`Owner (You)`) horizontally near the top of the viewport at 100% scale.
fn compute_reset_100(stage_w: f64, tree_w: f64) -> (f64, f64, f64) {
    if stage_w <= 1.0 || tree_w <= 1.0 {
        return (1.0, 0.0, 16.0);
    }
    (1.0, (stage_w - tree_w) / 2.0, 16.0)
}

/// Return `(stage_left, stage_top, stage_w, stage_h, tree_w, tree_h)` from the live DOM.
#[cfg(target_arch = "wasm32")]
fn measure_tree_canvas() -> Option<(f64, f64, f64, f64, f64, f64)> {
    use wasm_bindgen::JsCast;
    let doc = web_sys::window()?.document()?;
    let stage = doc.get_element_by_id("hierarchy-canvas-stage")?;
    let inner = doc.get_element_by_id("hierarchy-tree-inner")?;
    let inner_html = inner.dyn_ref::<web_sys::HtmlElement>()?;
    let rect = stage.get_bounding_client_rect();
    let stage_w = (stage.client_width() as f64).max(rect.width());
    let stage_h = (stage.client_height() as f64).max(rect.height());
    let tree_w = inner_html.offset_width() as f64;
    let tree_h = inner_html.offset_height() as f64;
    Some((rect.left(), rect.top(), stage_w, stage_h, tree_w, tree_h))
}

#[cfg(not(target_arch = "wasm32"))]
fn measure_tree_canvas() -> Option<(f64, f64, f64, f64, f64, f64)> {
    None
}

#[cfg(target_arch = "wasm32")]
fn capture_stage_pointer(pointer_id: i32, release: bool) {
    if let Some(stage) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("hierarchy-canvas-stage"))
    {
        if release {
            let _ = stage.release_pointer_capture(pointer_id);
        } else {
            let _ = stage.set_pointer_capture(pointer_id);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn capture_stage_pointer(_pointer_id: i32, _release: bool) {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ManualDraft {
    mode: &'static str, // "create" | "edit"
    target_agent_id: Option<String>,
    name: String,
    role: String,
    parent: ReportsToDto,
    working_folder: String,
    harness: String,
    core_mission: String,
    standing_rules: String,
    wider_warning: Option<String>,
    ack_wider: bool,
}

impl ManualDraft {
    fn new_create(parent: &HierarchyAgentDto) -> Self {
        Self {
            mode: "create",
            target_agent_id: None,
            name: String::new(),
            role: String::new(),
            parent: ReportsToDto::Agent {
                agent_id: parent.agent_id.clone(),
            },
            working_folder: parent.folder.clone().unwrap_or_default(),
            harness: parent.default_provider.clone().unwrap_or_default(),
            core_mission: String::new(),
            standing_rules: String::new(),
            wider_warning: None,
            ack_wider: false,
        }
    }

    fn new_edit(target: &HierarchyAgentDto) -> Self {
        Self {
            mode: "edit",
            target_agent_id: Some(target.agent_id.clone()),
            name: target.name.clone(),
            role: target.role.clone().unwrap_or_default(),
            parent: target.reports_to.clone(),
            working_folder: target.folder.clone().unwrap_or_default(),
            harness: target.default_provider.clone().unwrap_or_default(),
            core_mission: target.core_mission.clone(),
            standing_rules: target.additional_instructions.clone(),
            wider_warning: target.wider_than_parent_reason.clone(),
            ack_wider: false,
        }
    }
}

/// Build the ancestor + target + sibling highlight set when `Team Management` drawer is open so
/// unrelated branches dim cleanly while keeping the active branch sharply focused.
fn focus_branch_set(agents: &[HierarchyAgentDto], focus_id: &str) -> HashSet<String> {
    let mut keep = HashSet::new();
    keep.insert(focus_id.to_owned());
    let by_id: BTreeMap<&str, &HierarchyAgentDto> = agents
        .iter()
        .map(|a| (a.agent_id.as_str(), a))
        .collect();

    // Include ancestors up to root.
    let mut cur = focus_id;
    let mut guard = 0usize;
    while guard < 64 {
        guard += 1;
        let Some(rec) = by_id.get(cur) else { break };
        if let Some(pid) = rec.reports_to.parent_agent_id() {
            keep.insert(pid.to_owned());
            cur = pid;
        } else {
            break;
        }
    }
    // Include siblings sharing the same parent and direct children of focus_id.
    if let Some(target) = by_id.get(focus_id) {
        let parent_key = target.reports_to.clone();
        for a in agents {
            if a.reports_to == parent_key {
                keep.insert(a.agent_id.clone());
            }
            if a.reports_to.parent_agent_id() == Some(focus_id) {
                keep.insert(a.agent_id.clone());
            }
        }
    }
    keep
}

/// Choose the default supervisor to talk with in `Team Management` for a selected node:
/// - If the node is a supervisor or the Primary Agent, talk with it directly.
/// - Otherwise default to its branch supervisor, falling back to Primary Agent.
fn default_talking_with(
    agents: &[HierarchyAgentDto],
    primary_id: Option<&str>,
    selected_id: Option<&str>,
) -> Option<String> {
    if let Some(sel) = selected_id {
        if let Some(rec) = agents.iter().find(|a| a.agent_id == sel && a.status != "retired") {
            if rec.is_primary || rec.direct_report_count > 0 || rec.reports_to.is_owner() {
                return Some(rec.agent_id.clone());
            }
            if let Some(pid) = rec.reports_to.parent_agent_id() {
                return Some(pid.to_owned());
            }
            return Some(rec.agent_id.clone());
        }
    }
    primary_id
        .map(str::to_owned)
        .or_else(|| {
            agents
                .iter()
                .find(|a| a.status != "retired" && a.reports_to.is_owner())
                .map(|a| a.agent_id.clone())
        })
        .or_else(|| {
            agents
                .iter()
                .find(|a| a.status != "retired")
                .map(|a| a.agent_id.clone())
        })
}

#[component]
pub fn HierarchyTreeView(
    snapshot: Signal<HierarchySnapshotDto>,
    on_reload: EventHandler<()>,
    on_open_chat: EventHandler<String>,
    #[props(default)] on_open_proposals: EventHandler<()>,
    #[props(default)] initial_focus_agent: Signal<Option<String>>,
    #[props(default)] initial_open_team_mgmt: Signal<Option<String>>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let mut roll_ui = use_context::<RollUiCtx>();

    let mut scale = use_signal(|| 1.0_f64);
    let mut pan_x = use_signal(|| 0.0_f64);
    let mut pan_y = use_signal(|| 20.0_f64);
    // Active pointer pan: (pointer_id, start_client_x, start_client_y, orig_pan_x, orig_pan_y, moved)
    let mut pan_drag = use_signal(|| Option::<(i32, f64, f64, f64, f64, bool)>::None);
    let mut space_held = use_signal(|| false);
    let mut suppress_next_stage_click = use_signal(|| false);
    let mut last_auto_fit_count = use_signal(|| Option::<usize>::None);
    let mut selected_id = use_signal(|| Option::<String>::None);
    let mut inspector_open = use_signal(|| false);
    let mut team_mgmt_open = use_signal(|| false);
    let mut talking_with_id = use_signal(|| Option::<String>::None);
    let mut drawer_tab = use_signal(|| "chat"); // "chat" | "manual"
    let mut manual_draft = use_signal(ManualDraft::default);
    let mut unplaced_open = use_signal(|| false);
    let mut dragging_id = use_signal(|| Option::<String>::None);
    let mut pending_reparent = use_signal(|| Option::<(String, ReportsToDto)>::None);
    let mut active_tm_sid = use_signal(|| Option::<String>::None);
    let mut tm_busy = use_signal(|| false);
    let mut status_msg = use_signal(|| Option::<String>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);

    // Sync cross-view navigation from List ("Reports to X" / "Tree" / "Team Mgmt").
    use_effect(move || {
        let focus_req = initial_focus_agent.read().clone();
        if let Some(fid) = focus_req {
            selected_id.set(Some(fid));
            inspector_open.set(true);
            initial_focus_agent.set(None);
        }
        let tm_req = initial_open_team_mgmt.read().clone();
        if let Some(tm_id) = tm_req {
            let snap = snapshot.read().clone();
            let chosen = default_talking_with(&snap.agents, snap.primary_agent_id.as_deref(), Some(&tm_id))
                .unwrap_or_else(|| tm_id.clone());
            selected_id.set(Some(tm_id.clone()));
            talking_with_id.set(Some(chosen.clone()));
            if let Some(parent_rec) = snap.agents.iter().find(|a| a.agent_id == chosen) {
                manual_draft.set(ManualDraft::new_create(parent_rec));
            }
            inspector_open.set(false);
            team_mgmt_open.set(true);
            drawer_tab.set("chat");
            initial_open_team_mgmt.set(None);
        }
    });

    let apply_fit = move || {
        let mut s = scale;
        let mut px = pan_x;
        let mut py = pan_y;
        if let Some((_, _, sw, sh, tw, th)) = measure_tree_canvas() {
            let (ns, nx, ny) = compute_fit_viewport(sw, sh, tw, th);
            s.set(ns);
            px.set(nx);
            py.set(ny);
        }
    };

    let apply_reset_100 = move || {
        let mut s = scale;
        let mut px = pan_x;
        let mut py = pan_y;
        if let Some((_, _, sw, _, tw, _)) = measure_tree_canvas() {
            let (ns, nx, ny) = compute_reset_100(sw, tw);
            s.set(ns);
            px.set(nx);
            py.set(ny);
        } else {
            s.set(1.0);
            px.set(0.0);
            py.set(16.0);
        }
    };

    let scale_center = move |factor: f64| {
        let mut s = scale;
        let mut px = pan_x;
        let mut py = pan_y;
        let cur_s = *s.peek();
        let cur_x = *px.peek();
        let cur_y = *py.peek();
        let (ax, ay) = measure_tree_canvas()
            .map(|(_, _, sw, sh, _, _)| (sw / 2.0, sh / 2.0))
            .unwrap_or((480.0, 320.0));
        let (ns, nx, ny) = compute_scale_at(cur_s, cur_x, cur_y, cur_s * factor, ax, ay);
        s.set(ns);
        px.set(nx);
        py.set(ny);
    };

    // Auto-fit once on initial mount (and when the rendered placed tree populates from empty)
    // so large 25–50+ agent hierarchies always open cleanly framed with zero clipping.
    use_effect(move || {
        let snap_now = snapshot.read();
        let placed_count = snap_now
            .agents
            .iter()
            .filter(|a| a.status != "retired" && !a.reports_to.is_unplaced())
            .count();
        drop(snap_now);
        let prev = *last_auto_fit_count.peek();
        let should_fit = match prev {
            None => true,
            Some(0) if placed_count > 0 => true,
            _ => false,
        };
        if should_fit {
            last_auto_fit_count.set(Some(placed_count));
            spawn(async move {
                crate::clock::next_frame_or_ms(50).await;
                crate::clock::next_frame_or_ms(50).await;
                apply_fit();
            });
        }
    });

    // Lazily open persistent Team Management session whenever drawer opens or talking_with changes.
    let open_tm_session = move |aid: String| {
        spawn(async move {
            tm_busy.set(true);
            error_msg.set(None);
            match hierarchy_api::open_team_mgmt(&aid).await {
                Ok(v) => {
                    let sid = v["session_id"].as_str().map(str::to_owned);
                    active_tm_sid.set(sid);
                    on_reload.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e.message));
                }
            }
            tm_busy.set(false);
        });
    };

    let snap = snapshot.read().clone();
    let active_agents: Vec<HierarchyAgentDto> = snap
        .agents
        .iter()
        .filter(|a| a.status != "retired")
        .cloned()
        .collect();
    let unplaced_agents: Vec<HierarchyAgentDto> = active_agents
        .iter()
        .filter(|a| a.reports_to.is_unplaced())
        .cloned()
        .collect();

    // Top-level children directly under Owner (You): Primary Agent anchored first, then direct supervisors.
    let mut owner_children: Vec<HierarchyAgentDto> = active_agents
        .iter()
        .filter(|a| a.reports_to.is_owner())
        .cloned()
        .collect();
    owner_children.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let mut children_by_parent: BTreeMap<String, Vec<HierarchyAgentDto>> = BTreeMap::new();
    for a in &active_agents {
        if let Some(pid) = a.reports_to.parent_agent_id() {
            children_by_parent
                .entry(pid.to_owned())
                .or_default()
                .push(a.clone());
        }
    }
    for kids in children_by_parent.values_mut() {
        kids.sort_by(|a, b| {
            b.direct_report_count
                .cmp(&a.direct_report_count)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }

    let focus_set: Option<HashSet<String>> = if team_mgmt_open() {
        talking_with_id()
            .as_deref()
            .or_else(|| selected_id().as_deref().map(|_| ""))
            .filter(|s| !s.is_empty())
            .map(|fid| focus_branch_set(&active_agents, fid))
            .or_else(|| {
                selected_id()
                    .as_deref()
                    .map(|fid| focus_branch_set(&active_agents, fid))
            })
    } else {
        None
    };

    let selected_agent = selected_id()
        .as_deref()
        .and_then(|id| active_agents.iter().find(|a| a.agent_id == id))
        .cloned();
    let talking_with_agent = talking_with_id()
        .as_deref()
        .and_then(|id| active_agents.iter().find(|a| a.agent_id == id))
        .cloned();

    // Candidates for "Talking with" switcher: Primary Agent + all active Supervisors (or agents reporting to Owner).
    let mut talking_candidates: Vec<HierarchyAgentDto> = active_agents
        .iter()
        .filter(|a| a.is_primary || a.direct_report_count > 0 || a.reports_to.is_owner())
        .cloned()
        .collect();
    if let Some(ref cur) = talking_with_agent {
        if !talking_candidates.iter().any(|c| c.agent_id == cur.agent_id) {
            talking_candidates.push(cur.clone());
        }
    }
    talking_candidates.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let pending_proposals = snap.proposals.clone();
    let pending_roster_proposals = snap.roster_proposals.clone();
    let pending_count = snap.total_pending_proposals();
    let has_review_gate_pending = pending_roster_proposals
        .iter()
        .any(|p| p.card_view.risk.alters_review_gates || !p.card_view.review_gate_warnings.is_empty());

    let name_of = {
        let agents_ref = active_agents.clone();
        move |parent: &ReportsToDto| -> String {
            match parent {
                ReportsToDto::Owner => "Owner (You)".to_owned(),
                ReportsToDto::Unplaced => "Unplaced".to_owned(),
                ReportsToDto::Agent { agent_id } => agents_ref
                    .iter()
                    .find(|a| a.agent_id == *agent_id)
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| agent_id.clone()),
            }
        }
    };

    let scale_pct = (scale() * 100.0).round() as i32;
    let is_panning = pan_drag().is_some();
    let grid_step = (24.0 * scale()).clamp(10.0, 48.0);
    let stage_cursor_cls = if is_panning {
        "cursor-grabbing"
    } else if space_held() {
        "cursor-grab"
    } else {
        "cursor-grab"
    };

    rsx! {
        div {
            class: "hierarchy-tree-shell relative flex-1 flex min-h-0 min-w-0 bg-bg text-fg overflow-hidden",
            "data-proto-agent-teams-preview": "hierarchy-tree",

            // Left / Main Orthogonal Tree Canvas
            div { class: "hierarchy-tree-viewport relative flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden",
                // Slim status / feedback banners
                if snap.privacy_mode && snap.private_omitted > 0 {
                    div { class: "shrink-0 px-3 py-1.5 bg-yellow/10 border-b border-yellow/30 text-yellow text-[11.5px] flex items-center gap-2",
                        span { "Privacy Mode active: {snap.private_omitted} Private Project agent(s) omitted." }
                    }
                }
                if let Some(err) = error_msg() {
                    div { class: "shrink-0 px-3 py-1.5 bg-red/15 border-b border-red/40 text-red text-[11.5px] flex items-center justify-between gap-2",
                        span { "{err}" }
                        button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| error_msg.set(None), "×" }
                    }
                }
                if let Some(ok) = status_msg() {
                    div { class: "shrink-0 px-3 py-1.5 bg-green/12 border-b border-green/35 text-green text-[11.5px] flex items-center justify-between gap-2",
                        span { "{ok}" }
                        button { r#type: "button", class: "cursor-pointer px-1", onclick: move |_| status_msg.set(None), "×" }
                    }
                }

                // Infinite Pan + Cursor-Anchored Scale Node-Graph Canvas (zero clip walls)
                div {
                    id: "hierarchy-canvas-stage",
                    tabindex: "0",
                    class: "hierarchy-canvas-stage relative flex-1 min-h-0 overflow-hidden select-none outline-none {stage_cursor_cls}",
                    style: "background-image: radial-gradient(circle, color-mix(in srgb, var(--line2) 55%, transparent) 1px, transparent 1px); background-size: {grid_step:.2}px {grid_step:.2}px; background-position: {pan_x():.2}px {pan_y():.2}px; touch-action: none;",
                    "data-pan-x": "{pan_x():.1}",
                    "data-pan-y": "{pan_y():.1}",
                    "data-scale": "{scale():.4}",
                    "data-panning": if is_panning { "yes" } else { "no" },
                    onwheel: move |e: WheelEvent| {
                        e.prevent_default();
                        let dy = match e.delta() {
                            dioxus::html::geometry::WheelDelta::Pixels(v) => v.y,
                            dioxus::html::geometry::WheelDelta::Lines(v) => v.y * 40.0,
                            dioxus::html::geometry::WheelDelta::Pages(v) => v.y * 800.0,
                        };
                        if dy.abs() < 1e-6 {
                            return;
                        }
                        let pt = e.client_coordinates();
                        let (ax, ay) = measure_tree_canvas()
                            .map(|(left, top, _, _, _, _)| (pt.x - left, pt.y - top))
                            .unwrap_or((pt.x, pt.y));
                        let cur_s = *scale.peek();
                        let cur_x = *pan_x.peek();
                        let cur_y = *pan_y.peek();
                        let target_s = cur_s * (-dy * 0.0015).exp();
                        let (ns, nx, ny) = compute_scale_at(cur_s, cur_x, cur_y, target_s, ax, ay);
                        scale.set(ns);
                        pan_x.set(nx);
                        pan_y.set(ny);
                    },
                    onpointerdown: move |e: PointerEvent| {
                        let btn = e.trigger_button();
                        let primary = btn == Some(dioxus::html::input_data::MouseButton::Primary);
                        let middle = btn == Some(dioxus::html::input_data::MouseButton::Auxiliary);
                        if !primary && !middle {
                            return;
                        }
                        e.prevent_default();
                        let pt = e.client_coordinates();
                        let pid = e.pointer_id();
                        capture_stage_pointer(pid, false);
                        pan_drag.set(Some((pid, pt.x, pt.y, *pan_x.peek(), *pan_y.peek(), false)));
                    },
                    onpointermove: move |e: PointerEvent| {
                        let Some((pid, x0, y0, px0, py0, moved)) = *pan_drag.peek() else {
                            return;
                        };
                        if e.pointer_id() != pid {
                            return;
                        }
                        let pt = e.client_coordinates();
                        let dx = pt.x - x0;
                        let dy = pt.y - y0;
                        let now_moved = moved || (dx.abs() + dy.abs()) > 3.0;
                        if now_moved != moved {
                            pan_drag.set(Some((pid, x0, y0, px0, py0, now_moved)));
                        }
                        pan_x.set(px0 + dx);
                        pan_y.set(py0 + dy);
                    },
                    onpointerup: move |e: PointerEvent| {
                        if let Some((pid, _, _, _, _, moved)) = pan_drag.take() {
                            capture_stage_pointer(pid, true);
                            if moved {
                                suppress_next_stage_click.set(true);
                            }
                        }
                        let _ = e;
                    },
                    onpointercancel: move |e: PointerEvent| {
                        if let Some((pid, _, _, _, _, _)) = pan_drag.take() {
                            capture_stage_pointer(pid, true);
                        }
                        let _ = e;
                    },
                    onkeydown: move |e: KeyboardEvent| {
                        match e.key() {
                            Key::Character(ref s) if s == " " => {
                                e.prevent_default();
                                space_held.set(true);
                            }
                            Key::Character(ref s) if s == "0" => {
                                e.prevent_default();
                                apply_fit();
                            }
                            Key::Character(ref s) if s == "1" => {
                                e.prevent_default();
                                apply_reset_100();
                            }
                            Key::Character(ref s) if s == "+" || s == "=" => {
                                e.prevent_default();
                                scale_center(1.2);
                            }
                            Key::Character(ref s) if s == "-" => {
                                e.prevent_default();
                                scale_center(1.0 / 1.2);
                            }
                            _ => {}
                        }
                    },
                    onkeyup: move |e: KeyboardEvent| {
                        if matches!(e.key(), Key::Character(ref s) if s == " ") {
                            space_held.set(false);
                        }
                    },
                    onblur: move |_| {
                        space_held.set(false);
                        if let Some((pid, _, _, _, _, _)) = pan_drag.take() {
                            capture_stage_pointer(pid, true);
                        }
                    },
                    onclick: move |_| {
                        if suppress_next_stage_click.take() {
                            return;
                        }
                        if !team_mgmt_open() {
                            inspector_open.set(false);
                        }
                    },
                    div {
                        id: "hierarchy-tree-inner",
                        class: "hierarchy-tree-inner absolute left-0 top-0 w-max inline-flex flex-col items-center p-10 origin-top-left",
                        style: "transform: translate3d({pan_x():.2}px, {pan_y():.2}px, 0) scale({scale():.4}); will-change: transform;",

                        // Root Node: Owner (You) — always anchored at top & drop target
                        div {
                            class: "hierarchy-owner-node px-5 py-2.5 rounded-full border border-blue/50 bg-panel shadow-md flex items-center gap-2.5 select-none",
                            "data-node-id": "owner",
                            onpointerdown: move |e: PointerEvent| {
                                if e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Primary) && !space_held() {
                                    e.stop_propagation();
                                }
                            },
                            ondragover: move |e| e.prevent_default(),
                            ondrop: move |e| {
                                e.prevent_default();
                                if let Some(drag_aid) = dragging_id.take() {
                                    pending_reparent.set(Some((drag_aid, ReportsToDto::Owner)));
                                }
                            },
                            span { class: "size-2.5 rounded-full bg-blue shrink-0" }
                            span { class: "text-[13px] font-semibold text-fg-strong", "Owner (You)" }
                            if snap.primary_agent_id.is_none() {
                                span { class: "text-[11px] text-muted ml-1", "· Choose Primary Agent above" }
                            }
                        }

                        if owner_children.is_empty() {
                            div { class: "mt-8 max-w-md rounded-xl border border-line bg-panel/70 px-6 py-5 text-center text-[12.5px] text-muted flex flex-col items-center gap-2.5",
                                div { class: "text-fg-strong font-semibold text-[13.5px]", "Your Agent Hierarchy Tree is ready" }
                                div { "Pick your Primary Agent (Digital Twin) in the header above, or expand Unplaced agents below to place supervisors under Owner (You)." }
                            }
                        } else {
                            // Vertical stem down from Owner (You)
                            div { class: "w-[1.5px] h-6 bg-blue/35" }

                            // Top-level row under Owner (You): Primary Agent anchored first, then direct supervisors
                            div { class: "hierarchy-children-row flex items-start justify-center gap-6",
                                for child in owner_children.iter() {
                                    HierarchyBranch {
                                        key: "{child.agent_id}",
                                        node: child.clone(),
                                        children_map: children_by_parent.clone(),
                                        selected_id: selected_id(),
                                        focus_set: focus_set.clone(),
                                        space_held: space_held(),
                                        on_select: move |aid: String| {
                                            selected_id.set(Some(aid.clone()));
                                            if !team_mgmt_open() {
                                                inspector_open.set(true);
                                            }
                                        },
                                        on_open_tm: move |aid: String| {
                                            selected_id.set(Some(aid.clone()));
                                            let chosen = default_talking_with(
                                                &snapshot.read().agents,
                                                snapshot.read().primary_agent_id.as_deref(),
                                                Some(&aid),
                                            )
                                            .unwrap_or_else(|| aid.clone());
                                            talking_with_id.set(Some(chosen.clone()));
                                            if let Some(p) = snapshot.read().agents.iter().find(|a| a.agent_id == chosen) {
                                                manual_draft.set(ManualDraft::new_create(p));
                                            }
                                            inspector_open.set(false);
                                            team_mgmt_open.set(true);
                                            drawer_tab.set("chat");
                                            open_tm_session(chosen);
                                        },
                                        on_drag_start: move |aid: String| {
                                            dragging_id.set(Some(aid));
                                        },
                                        on_drop_onto: move |target_parent_id: String| {
                                            if let Some(drag_aid) = dragging_id.take() {
                                                if drag_aid != target_parent_id {
                                                    pending_reparent.set(Some((
                                                        drag_aid,
                                                        ReportsToDto::Agent {
                                                            agent_id: target_parent_id,
                                                        },
                                                    )));
                                                }
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                }

                // Bottom-left Collapsible Unplaced Agents Pill + Popover
                div {
                    class: "absolute left-4 bottom-4 z-20 flex flex-col items-start gap-2",
                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                    if unplaced_open() && !unplaced_agents.is_empty() {
                        div { class: "hierarchy-unplaced-panel w-[300px] max-h-[280px] overflow-y-auto rounded-xl border border-line2 bg-panel shadow-xl p-2.5 flex flex-col gap-1.5 text-[12px]",
                            div { class: "flex items-center justify-between px-1 pb-1 border-b border-line",
                                span { class: "font-semibold text-fg-strong", "Unplaced agents ({unplaced_agents.len()})" }
                                button { r#type: "button", class: "text-muted hover:text-fg cursor-pointer px-1", onclick: move |_| unplaced_open.set(false), "×" }
                            }
                            for u in unplaced_agents.iter() {
                                {
                                    let uid = u.agent_id.clone();
                                    let uid_sel = u.agent_id.clone();
                                    let eligible_parents: Vec<HierarchyAgentDto> = active_agents
                                        .iter()
                                        .filter(|p| p.agent_id != uid && p.is_private == u.is_private)
                                        .cloned()
                                        .collect();
                                    rsx! {
                                        div { key: "{u.agent_id}", class: "px-2 py-1.5 rounded-lg bg-bg/70 border border-line flex items-center justify-between gap-2",
                                            div { class: "min-w-0 flex-1",
                                                div { class: "font-medium text-fg-strong truncate", "{privacy.text(&u.name)}" }
                                                if let Some(ref r) = u.role {
                                                    div { class: "text-[10.5px] text-muted truncate", "{privacy.text(r)}" }
                                                }
                                            }
                                            select {
                                                class: "h-6 max-w-[125px] rounded border border-line2 bg-panel px-1.5 text-[11px] text-fg outline-none focus:border-blue",
                                                value: "",
                                                onchange: move |e| {
                                                    let v = e.value();
                                                    if v == "__owner__" {
                                                        pending_reparent.set(Some((uid_sel.clone(), ReportsToDto::Owner)));
                                                    } else if !v.is_empty() {
                                                        pending_reparent.set(Some((
                                                            uid_sel.clone(),
                                                            ReportsToDto::Agent { agent_id: v },
                                                        )));
                                                    }
                                                },
                                                option { value: "", "Set parent…" }
                                                option { value: "__owner__", "Owner (You)" }
                                                for p in eligible_parents.iter() {
                                                    option { key: "{p.agent_id}", value: "{p.agent_id}", "{privacy.text(&p.name)}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "hierarchy-unplaced-pill h-8 px-3 rounded-full border border-line2 bg-panel/95 shadow-lg text-[12px] text-fg hover:border-blue flex items-center gap-2 cursor-pointer",
                        onclick: move |_| unplaced_open.toggle(),
                        span { class: "size-2 rounded-full bg-muted" }
                        span { "Unplaced agents ({unplaced_agents.len()})" }
                        span { class: "text-muted text-[10px]", if unplaced_open() { "▾" } else { "▸" } }
                    }
                }

                // Bottom-center Drag-to-Reparent Confirmation Bar (always confirmed!)
                if let Some((move_aid, target_parent)) = pending_reparent() {
                    {
                        let agent_name = active_agents
                            .iter()
                            .find(|a| a.agent_id == move_aid)
                            .map(|a| privacy.text(&a.name))
                            .unwrap_or_else(|| move_aid.clone());
                        let parent_label = name_of(&target_parent);
                        let move_id_go = move_aid.clone();
                        let target_go = target_parent.clone();
                        rsx! {
                            div {
                                class: "hierarchy-reparent-bar absolute left-1/2 -translate-x-1/2 bottom-4 z-30 rounded-xl border border-blue/60 bg-panel px-4 py-2.5 shadow-2xl flex items-center gap-3 text-[12px]",
                                onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                span { class: "text-fg-strong",
                                    "Move "
                                    strong { "{agent_name}" }
                                    " under "
                                    strong { "{parent_label}" }
                                    "?"
                                }
                                button {
                                    r#type: "button",
                                    class: "h-7 px-3 rounded-lg bg-blue text-accent-ink font-semibold cursor-pointer hover:brightness-110",
                                    onclick: move |_| {
                                        let aid = move_id_go.clone();
                                        let np = target_go.clone();
                                        pending_reparent.set(None);
                                        spawn(async move {
                                            match hierarchy_api::reparent_agent(&aid, &np).await {
                                                Ok(v) => {
                                                    if v["wider_than_parent"].as_bool() == Some(true) {
                                                        status_msg.set(Some("Moved. Note: this agent has wider bounds than its new parent.".into()));
                                                    } else {
                                                        status_msg.set(Some("Reporting relationship updated.".into()));
                                                    }
                                                    on_reload.call(());
                                                    roll_ui.bump_refresh();
                                                }
                                                Err(e) => error_msg.set(Some(e.message)),
                                            }
                                        });
                                    },
                                    "Confirm"
                                }
                                button {
                                    r#type: "button",
                                    class: "h-7 px-2.5 rounded-lg border border-line2 bg-bg text-fg cursor-pointer hover:border-blue",
                                    onclick: move |_| pending_reparent.set(None),
                                    "Cancel"
                                }
                            }
                        }
                    }
                }

                // Bottom-right Scale Controls + Floating Proposal Review Pill
                div {
                    class: "absolute right-4 bottom-4 z-20 flex items-center gap-2",
                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                    if pending_count > 0 {
                        button {
                            r#type: "button",
                            class: if has_review_gate_pending {
                                "hierarchy-proposals-pill h-8 px-3 rounded-full border border-red/60 bg-red/15 text-red font-semibold text-[12px] shadow-lg cursor-pointer hover:bg-red/25 flex items-center gap-1.5"
                            } else {
                                "hierarchy-proposals-pill h-8 px-3 rounded-full border border-yellow/60 bg-yellow/15 text-yellow font-semibold text-[12px] shadow-lg cursor-pointer hover:bg-yellow/25 flex items-center gap-1.5"
                            },
                            onclick: move |_| on_open_proposals.call(()),
                            span {
                                class: if has_review_gate_pending {
                                    "size-2 rounded-full bg-red"
                                } else {
                                    "size-2 rounded-full bg-yellow"
                                },
                            }
                            span {
                                if pending_count == 1 {
                                    "1 pending proposal"
                                } else {
                                    "{pending_count} pending proposals"
                                }
                            }
                        }
                    }
                    div { class: "hierarchy-scale-controls inline-flex items-center gap-0.5 p-0.5 rounded-lg border border-line2 bg-panel/95 shadow-lg text-[11.5px]",
                        button {
                            r#type: "button",
                            class: "hierarchy-scale-out h-6 w-6 rounded hover:bg-raised cursor-pointer",
                            title: "Scale out (-)",
                            onclick: move |_| scale_center(1.0 / 1.2),
                            "−"
                        }
                        span { class: "hierarchy-scale-pct px-1.5 tabular-nums text-muted min-w-[42px] text-center", "{scale_pct}%" }
                        button {
                            r#type: "button",
                            class: "hierarchy-scale-in h-6 w-6 rounded hover:bg-raised cursor-pointer",
                            title: "Scale in (+)",
                            onclick: move |_| scale_center(1.2),
                            "+"
                        }
                        div { class: "w-px h-4 bg-line mx-0.5" }
                        button {
                            r#type: "button",
                            class: "hierarchy-scale-fit h-6 px-2 rounded hover:bg-raised text-fg cursor-pointer",
                            title: "Fit entire org tree in view (0)",
                            onclick: move |_| apply_fit(),
                            "Fit"
                        }
                        button {
                            r#type: "button",
                            class: "hierarchy-scale-100 h-6 px-2 rounded hover:bg-raised text-muted hover:text-fg cursor-pointer",
                            title: "Reset to 100% centered on Owner (1)",
                            onclick: move |_| apply_reset_100(),
                            "100%"
                        }
                    }
                }
            }

            // On-Demand Inspector Drawer (only when a node is clicked and Team Mgmt drawer is closed)
            if inspector_open() && !team_mgmt_open() {
                if let Some(ref ag) = selected_agent {
                    {
                        let aid_tm = ag.agent_id.clone();
                        let aid_rep = ag.agent_id.clone();
                        let sid_open = ag.active_session_id.clone();
                        let eligible_parents: Vec<HierarchyAgentDto> = active_agents
                            .iter()
                            .filter(|p| p.agent_id != ag.agent_id && p.is_private == ag.is_private)
                            .cloned()
                            .collect();
                        let cur_parent_val = match &ag.reports_to {
                            ReportsToDto::Unplaced => "__unplaced__".to_owned(),
                            ReportsToDto::Owner => "__owner__".to_owned(),
                            ReportsToDto::Agent { agent_id } => agent_id.clone(),
                        };
                        rsx! {
                            div { class: "hierarchy-inspector w-[320px] shrink-0 border-l border-line bg-panel flex flex-col min-h-0 text-[12px]",
                                div { class: "shrink-0 px-4 py-3 border-b border-line flex items-start justify-between gap-2",
                                    div { class: "min-w-0",
                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                            span { class: "font-semibold text-[13.5px] text-fg-strong truncate", "{privacy.text(&ag.name)}" }
                                            if ag.is_primary {
                                                span { class: "px-1.5 py-0.5 rounded bg-purple/20 text-purple text-[10px] font-bold tracking-wide", "DIGITAL TWIN" }
                                            }
                                        }
                                        div { class: "text-[11px] font-mono text-faint mt-0.5", "{ag.agent_id}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "h-6 w-6 rounded hover:bg-raised text-muted hover:text-fg cursor-pointer shrink-0",
                                        title: "Close inspector",
                                        onclick: move |_| inspector_open.set(false),
                                        "×"
                                    }
                                }
                                div { class: "flex-1 overflow-y-auto p-4 flex flex-col gap-3",
                                    if ag.wider_than_parent {
                                        div { class: "rounded-lg border border-yellow/50 bg-yellow/10 px-3 py-2 text-[11.5px] text-yellow",
                                            div { class: "font-semibold", "Wider than parent" }
                                            if let Some(ref why) = ag.wider_than_parent_reason {
                                                div { class: "mt-0.5 opacity-90", "{why}" }
                                            }
                                        }
                                    }
                                    div { class: "grid grid-cols-[76px_1fr] gap-y-1.5 text-[11.5px]",
                                        span { class: "text-muted", "Role" }
                                        span { class: "text-fg", "{ag.role.as_deref().unwrap_or(\"—\")}" }
                                        span { class: "text-muted", "Harness" }
                                        span { class: "font-mono text-fg", "{ag.default_provider.as_deref().unwrap_or(\"—\")}" }
                                        span { class: "text-muted", "Folder" }
                                        span { class: "font-mono text-fg truncate", "{ag.folder.as_deref().map(short_folder_name).unwrap_or_else(|| \"—\".into())}" }
                                        span { class: "text-muted", "Reports to" }
                                        span { class: "text-fg", "{name_of(&ag.reports_to)}" }
                                        span { class: "text-muted", "Directs" }
                                        span { class: "text-fg", "{ag.direct_report_count}" }
                                        span { class: "text-muted", "Operations" }
                                        span { class: "text-fg",
                                            if ag.active_session_id.is_none() {
                                                "Ready (Unstarted)"
                                            } else if ag.is_running {
                                                "Running"
                                            } else {
                                                "Idle"
                                            }
                                        }
                                    }
                                    if !ag.core_mission.is_empty() {
                                        div {
                                            div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-faint mb-1", "Core Mission" }
                                            div { class: "rounded-lg border border-line bg-bg/60 p-2.5 text-[11.5px] whitespace-pre-wrap text-fg-dim", "{privacy.text(&ag.core_mission)}" }
                                        }
                                    }
                                    if !ag.is_primary {
                                        div {
                                            div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-faint mb-1", "Change Parent" }
                                            select {
                                                class: "w-full h-7 rounded-lg border border-line2 bg-bg px-2 text-[12px] text-fg outline-none focus:border-blue",
                                                value: "{cur_parent_val}",
                                                onchange: move |e| {
                                                    let v = e.value();
                                                    let np = if v == "__owner__" {
                                                        ReportsToDto::Owner
                                                    } else if v == "__unplaced__" {
                                                        ReportsToDto::Unplaced
                                                    } else {
                                                        ReportsToDto::Agent { agent_id: v }
                                                    };
                                                    pending_reparent.set(Some((aid_rep.clone(), np)));
                                                },
                                                option { value: "__unplaced__", "Unplaced" }
                                                option { value: "__owner__", "Owner (You)" }
                                                for p in eligible_parents.iter() {
                                                    option { key: "{p.agent_id}", value: "{p.agent_id}", "{privacy.text(&p.name)}" }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "shrink-0 p-3 border-t border-line flex items-center gap-2",
                                    button {
                                        r#type: "button",
                                        class: "hierarchy-open-tm-btn flex-1 h-8 px-3 rounded-lg bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                                        onclick: move |_| {
                                            let chosen = default_talking_with(
                                                &snapshot.read().agents,
                                                snapshot.read().primary_agent_id.as_deref(),
                                                Some(&aid_tm),
                                            )
                                            .unwrap_or_else(|| aid_tm.clone());
                                            talking_with_id.set(Some(chosen.clone()));
                                            if let Some(p) = snapshot.read().agents.iter().find(|a| a.agent_id == chosen) {
                                                manual_draft.set(ManualDraft::new_create(p));
                                            }
                                            inspector_open.set(false);
                                            team_mgmt_open.set(true);
                                            drawer_tab.set("chat");
                                            open_tm_session(chosen);
                                        },
                                        "✦ Team Mgmt"
                                    }
                                    if let Some(sid) = sid_open {
                                        button {
                                            r#type: "button",
                                            class: "h-8 px-3 rounded-lg border border-line2 bg-bg text-fg text-[12px] cursor-pointer hover:border-blue",
                                            onclick: move |_| on_open_chat.call(sid.clone()),
                                            "Open chat"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Side-by-Side Persistent Rollable Team Management Drawer (Figure 1)
            if team_mgmt_open() {
                {
                    let cur_tw = talking_with_agent.clone();
                    let cur_tw_id = cur_tw.as_ref().map(|a| a.agent_id.clone()).unwrap_or_default();
                    let tm_sid_live = active_tm_sid()
                        .or_else(|| cur_tw.as_ref().and_then(|a| a.team_mgmt_session_id.clone()));
                    let draft = manual_draft.read().clone();
                    let tw_subordinates: Vec<HierarchyAgentDto> = active_agents
                        .iter()
                        .filter(|a| a.reports_to.parent_agent_id() == Some(cur_tw_id.as_str()))
                        .cloned()
                        .collect();
                    rsx! {
                        div {
                            class: "hierarchy-tm-drawer w-[420px] shrink-0 border-l border-line2 bg-panel flex flex-col min-h-0 text-[12px] shadow-2xl",
                            // Drawer Header: Title + Talking with Switcher + Roll + Close
                            div { class: "shrink-0 px-3.5 py-2.5 border-b border-line flex flex-col gap-2",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-1.5 font-semibold text-[13px] text-fg-strong",
                                        span { class: "text-blue", "✦" }
                                        span { "Team Management" }
                                    }
                                    div { class: "flex items-center gap-1.5",
                                        if !cur_tw_id.is_empty() {
                                            {
                                                let aid_roll = cur_tw_id.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "hierarchy-tm-roll-btn h-6 px-2 rounded-md border border-line2 bg-bg text-fg text-[11px] cursor-pointer hover:border-blue disabled:opacity-50",
                                                        disabled: tm_busy(),
                                                        title: "Roll Team Management session without interrupting Operations or mailboxes",
                                                        onclick: move |_| {
                                                            let aid = aid_roll.clone();
                                                            spawn(async move {
                                                                tm_busy.set(true);
                                                                error_msg.set(None);
                                                                match hierarchy_api::roll_team_mgmt(&aid).await {
                                                                    Ok(v) => {
                                                                        active_tm_sid.set(v["session_id"].as_str().map(str::to_owned));
                                                                        status_msg.set(Some("Team Management session rolled cleanly (Operations & mailbox untouched).".into()));
                                                                        on_reload.call(());
                                                                    }
                                                                    Err(e) => error_msg.set(Some(e.message)),
                                                                }
                                                                tm_busy.set(false);
                                                            });
                                                        },
                                                        "↺ Roll"
                                                    }
                                                }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "hierarchy-tm-close-btn h-6 w-6 rounded hover:bg-raised text-muted hover:text-fg cursor-pointer",
                                            title: "Close Team Management drawer",
                                            onclick: move |_| team_mgmt_open.set(false),
                                            "×"
                                        }
                                    }
                                }
                                // Talking with switcher (resets draft & re-checks scope on switch!)
                                div { class: "flex items-center gap-2",
                                    span { class: "text-[11px] text-muted shrink-0", "Talking with:" }
                                    select {
                                        class: "hierarchy-talking-with-select flex-1 h-7 rounded-lg border border-line2 bg-bg px-2 text-[12px] text-fg-strong outline-none focus:border-blue",
                                        value: "{cur_tw_id}",
                                        onchange: move |e| {
                                            let next_id = e.value();
                                            if !next_id.is_empty() {
                                                talking_with_id.set(Some(next_id.clone()));
                                                active_tm_sid.set(None);
                                                if let Some(p) = snapshot.read().agents.iter().find(|a| a.agent_id == next_id) {
                                                    manual_draft.set(ManualDraft::new_create(p));
                                                }
                                                open_tm_session(next_id);
                                            }
                                        },
                                        for c in talking_candidates.iter() {
                                            option {
                                                key: "{c.agent_id}",
                                                value: "{c.agent_id}",
                                                if c.is_primary {
                                                    "{privacy.text(&c.name)} (Digital Twin)"
                                                } else {
                                                    "{privacy.text(&c.name)}"
                                                }
                                            }
                                        }
                                    }
                                }
                                // Shared-Draft Chat | Manual segmented tabs
                                div { class: "inline-flex items-center gap-1 p-0.5 rounded-lg bg-bg border border-line2 self-start",
                                    button {
                                        r#type: "button",
                                        class: if drawer_tab() == "chat" {
                                            "h-6 px-3 rounded-[6px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] cursor-pointer"
                                        } else {
                                            "h-6 px-3 rounded-[6px] text-muted hover:text-fg text-[11.5px] cursor-pointer"
                                        },
                                        onclick: move |_| drawer_tab.set("chat"),
                                        "Chat"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if drawer_tab() == "manual" {
                                            "h-6 px-3 rounded-[6px] bg-blue/20 text-fg-strong font-semibold text-[11.5px] cursor-pointer"
                                        } else {
                                            "h-6 px-3 rounded-[6px] text-muted hover:text-fg text-[11.5px] cursor-pointer"
                                        },
                                        onclick: move |_| drawer_tab.set("manual"),
                                        "Manual"
                                    }
                                }
                            }

                            // Drawer Body: Chat tab OR Manual tab (shared draft!)
                            if drawer_tab() == "chat" {
                                div { class: "flex-1 overflow-y-auto p-3.5 flex flex-col gap-3",
                                    div { class: "rounded-xl border border-line bg-bg/70 p-3 flex flex-col gap-2",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wide text-blue", "Persistent Session" }
                                            if tm_busy() {
                                                span { class: "text-[11px] text-muted", "Connecting…" }
                                            } else if tm_sid_live.is_some() {
                                                span { class: "text-[11px] text-green", "● Ready" }
                                            } else {
                                                span { class: "text-[11px] text-muted", "Not started" }
                                            }
                                        }
                                        div { class: "text-[11.5px] text-fg-dim",
                                            "Dedicated Team Management session under this agent's identity. Operational mail stays on Operations, and rolling here never interrupts active builds."
                                        }
                                        div { class: "flex items-center gap-2 pt-1",
                                            if let Some(sid) = tm_sid_live.clone() {
                                                button {
                                                    r#type: "button",
                                                    class: "flex-1 h-7 px-3 rounded-lg bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                                                    onclick: move |_| on_open_chat.call(sid.clone()),
                                                    "Open Team Mgmt chat"
                                                }
                                            } else if !cur_tw_id.is_empty() {
                                                {
                                                    let aid_start = cur_tw_id.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "flex-1 h-7 px-3 rounded-lg bg-blue text-accent-ink font-semibold text-[11.5px] cursor-pointer hover:brightness-110",
                                                            disabled: tm_busy(),
                                                            onclick: move |_| open_tm_session(aid_start.clone()),
                                                            "Start Team Mgmt session"
                                                        }
                                                    }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "h-7 px-2.5 rounded-lg border border-line2 bg-panel text-fg text-[11.5px] cursor-pointer hover:border-blue",
                                                onclick: move |_| drawer_tab.set("manual"),
                                                "Edit in Manual"
                                            }
                                        }
                                    }

                                    // Inline branch summary + quick edit buttons into shared Manual draft
                                    div { class: "flex flex-col gap-1.5",
                                        div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-faint",
                                            "Direct Subordinates ({tw_subordinates.len()})"
                                        }
                                        if tw_subordinates.is_empty() {
                                            div { class: "text-[11.5px] text-muted italic", "No direct subordinates yet. Craft one in Chat or switch to Manual." }
                                        } else {
                                            for sub in tw_subordinates.iter() {
                                                {
                                                    let sub_edit = sub.clone();
                                                    rsx! {
                                                        div { key: "{sub.agent_id}", class: "rounded-lg border border-line bg-bg/60 px-2.5 py-2 flex items-center justify-between gap-2",
                                                            div { class: "min-w-0",
                                                                div { class: "font-medium text-fg-strong truncate", "{privacy.text(&sub.name)}" }
                                                                div { class: "text-[10.5px] text-muted truncate",
                                                                    "{sub.role.as_deref().unwrap_or(\"Agent\")} · "
                                                                    if sub.active_session_id.is_none() { "Ready (Unstarted)" } else { "Active" }
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "h-6 px-2 rounded border border-line2 bg-panel text-[11px] text-fg cursor-pointer hover:border-blue",
                                                                onclick: move |_| {
                                                                    manual_draft.set(ManualDraft::new_edit(&sub_edit));
                                                                    drawer_tab.set("manual");
                                                                },
                                                                "Edit"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Pending proposals from this agent surfaced inline (both unified roster & legacy)
                                    {
                                        let matching_roster: Vec<RosterProposalDto> = pending_roster_proposals
                                            .iter()
                                            .filter(|p| p.requester_agent_id == cur_tw_id)
                                            .cloned()
                                            .collect();
                                        let matching_legacy: Vec<HierarchyProposalDto> = pending_proposals
                                            .iter()
                                            .filter(|p| p.requester_agent_id == cur_tw_id)
                                            .cloned()
                                            .collect();
                                        let total_matching = matching_roster.len() + matching_legacy.len();
                                        if total_matching > 0 {
                                            rsx! {
                                                div { class: "flex flex-col gap-2 pt-1",
                                                    div { class: "text-[10.5px] font-semibold uppercase tracking-wide text-yellow",
                                                        "Pending Proposals ({total_matching})"
                                                    }
                                                    for rp in matching_roster {
                                                        {
                                                            let rp_title = if !rp.card_view.summary_untrusted.is_empty() {
                                                                privacy.text(&rp.card_view.summary_untrusted)
                                                            } else if !rp.summary.is_empty() {
                                                                privacy.text(&rp.summary)
                                                            } else {
                                                                "Proposed roster update".to_owned()
                                                            };
                                                            let op_count = rp.card_view.risk.total_ops;
                                                            let is_gate = rp.card_view.risk.alters_review_gates
                                                                || !rp.card_view.review_gate_warnings.is_empty();
                                                            rsx! {
                                                                button {
                                                                    key: "{rp.proposal_id}",
                                                                    r#type: "button",
                                                                    class: if is_gate {
                                                                        "text-left rounded-lg border border-red/55 bg-red/10 px-3 py-2 hover:bg-red/15 cursor-pointer"
                                                                    } else {
                                                                        "text-left rounded-lg border border-yellow/50 bg-yellow/10 px-3 py-2 hover:bg-yellow/15 cursor-pointer"
                                                                    },
                                                                    onclick: move |_| on_open_proposals.call(()),
                                                                    div { class: "font-semibold text-fg-strong", "{rp_title}" }
                                                                    div {
                                                                        class: if is_gate {
                                                                            "text-[11px] text-red mt-0.5"
                                                                        } else {
                                                                            "text-[11px] text-yellow mt-0.5"
                                                                        },
                                                                        "{op_count} change(s) · Review proposal →"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                    for p in matching_legacy {
                                                        button {
                                                            key: "{p.proposal_id}",
                                                            r#type: "button",
                                                            class: "text-left rounded-lg border border-yellow/50 bg-yellow/10 px-3 py-2 hover:bg-yellow/15 cursor-pointer",
                                                            onclick: move |_| on_open_proposals.call(()),
                                                            div { class: "font-semibold text-fg-strong", "{privacy.text(&p.summary)}" }
                                                            div { class: "text-[11px] text-yellow mt-0.5", "{p.ops.len()} change(s) · Review full diff →" }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                }
                            } else {
                                // Manual Tab (Owner-only direct subordinate creation / starter-prompt editing)
                                div { class: "flex-1 overflow-y-auto p-3.5 flex flex-col gap-2.5",
                                    div { class: "flex items-center gap-1.5",
                                        button {
                                            r#type: "button",
                                            class: if draft.mode == "create" {
                                                "h-6 px-2.5 rounded-md bg-blue/20 text-fg-strong font-semibold text-[11px] cursor-pointer"
                                            } else {
                                                "h-6 px-2.5 rounded-md border border-line2 text-muted text-[11px] cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if let Some(ref p) = cur_tw {
                                                    manual_draft.set(ManualDraft::new_create(p));
                                                }
                                            },
                                            "+ New Subordinate"
                                        }
                                        if let Some(ref sel) = selected_agent {
                                            {
                                                let sel_cl = sel.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: if draft.mode == "edit" {
                                                            "h-6 px-2.5 rounded-md bg-blue/20 text-fg-strong font-semibold text-[11px] cursor-pointer"
                                                        } else {
                                                            "h-6 px-2.5 rounded-md border border-line2 text-muted text-[11px] cursor-pointer"
                                                        },
                                                        onclick: move |_| manual_draft.set(ManualDraft::new_edit(&sel_cl)),
                                                        "Edit {privacy.text(&sel.name)}"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    label { class: "flex flex-col gap-1",
                                        span { class: "text-[11px] text-muted", "Name" }
                                        crate::components::VoiceTextInput {
                                            class: "h-7 px-2 rounded-lg border border-line2 bg-bg text-fg outline-none focus:border-blue".to_owned(),
                                            placeholder: "e.g. Backend Lead".to_owned(),
                                            value: draft.name.clone(),
                                            oninput: move |e: FormEvent| manual_draft.write().name = e.value(),
                                        }
                                    }
                                    div { class: "grid grid-cols-2 gap-2",
                                        label { class: "flex flex-col gap-1",
                                            span { class: "text-[11px] text-muted", "Role" }
                                            crate::components::VoiceTextInput {
                                                class: "h-7 px-2 rounded-lg border border-line2 bg-bg text-fg outline-none focus:border-blue".to_owned(),
                                                placeholder: "e.g. Backend".to_owned(),
                                                value: draft.role.clone(),
                                                oninput: move |e: FormEvent| manual_draft.write().role = e.value(),
                                            }
                                        }
                                        label { class: "flex flex-col gap-1",
                                            span { class: "text-[11px] text-muted", "Harness" }
                                            select {
                                                class: "h-7 px-2 rounded-lg border border-line2 bg-bg text-fg outline-none focus:border-blue",
                                                value: "{draft.harness}",
                                                onchange: move |e| {
                                                    let mut d = manual_draft.write();
                                                    d.harness = e.value();
                                                    d.wider_warning = None;
                                                    d.ack_wider = false;
                                                },
                                                option { value: "", "Inherit parent" }
                                                for pr in snap.providers.iter() {
                                                    option { key: "{pr.id}", value: "{pr.id}", "{pr.label}" }
                                                }
                                            }
                                        }
                                    }
                                    label { class: "flex flex-col gap-1",
                                        span { class: "text-[11px] text-muted", "Working folder" }
                                        crate::components::VoiceTextInput {
                                            class: "h-7 px-2 rounded-lg border border-line2 bg-bg font-mono text-[11px] text-fg outline-none focus:border-blue".to_owned(),
                                            placeholder: "Inherit parent folder".to_owned(),
                                            value: draft.working_folder.clone(),
                                            oninput: move |e: FormEvent| {
                                                let mut d = manual_draft.write();
                                                d.working_folder = e.value();
                                                d.wider_warning = None;
                                                d.ack_wider = false;
                                            },
                                        }
                                    }
                                    label { class: "flex flex-col gap-1",
                                        span { class: "text-[11px] text-muted", "Core Mission (starter prompt)" }
                                        crate::components::VoiceTextArea {
                                            class: "min-h-[72px] p-2 rounded-lg border border-line2 bg-bg text-fg text-[11.5px] outline-none focus:border-blue".to_owned(),
                                            value: draft.core_mission.clone(),
                                            oninput: move |e: FormEvent| manual_draft.write().core_mission = e.value(),
                                        }
                                    }
                                    label { class: "flex flex-col gap-1",
                                        span { class: "text-[11px] text-muted", "Standing Rules (picked up on next Roll)" }
                                        crate::components::VoiceTextArea {
                                            class: "min-h-[72px] p-2 rounded-lg border border-line2 bg-bg text-fg text-[11.5px] outline-none focus:border-blue".to_owned(),
                                            value: draft.standing_rules.clone(),
                                            oninput: move |e: FormEvent| manual_draft.write().standing_rules = e.value(),
                                        }
                                    }

                                    if let Some(ref warn) = draft.wider_warning {
                                        div { class: "rounded-lg border border-yellow/60 bg-yellow/10 p-2.5 text-[11.5px] text-yellow flex flex-col gap-1.5",
                                            div { class: "font-semibold", "Wider than parent" }
                                            div { "{warn}" }
                                            label { class: "flex items-center gap-2 cursor-pointer text-fg-strong",
                                                input {
                                                    r#type: "checkbox",
                                                    checked: draft.ack_wider,
                                                    onchange: move |e| manual_draft.write().ack_wider = e.checked(),
                                                }
                                                span { "Allow bounds wider than parent (Owner override)" }
                                            }
                                        }
                                    }

                                    div { class: "pt-1 flex items-center justify-end gap-2",
                                        button {
                                            r#type: "button",
                                            class: "hierarchy-manual-save-btn h-8 px-3.5 rounded-lg bg-blue text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110",
                                            onclick: move |_| {
                                                let d = manual_draft.read().clone();
                                                let op = if d.mode == "edit" {
                                                    let Some(aid) = d.target_agent_id.clone() else {
                                                        error_msg.set(Some("Select an agent to edit".into()));
                                                        return;
                                                    };
                                                    HierarchyProposalOpDto::UpdateSubordinate {
                                                        agent_id: aid,
                                                        name: Some(d.name.clone()),
                                                        role: Some(d.role.clone()),
                                                        working_folder: (!d.working_folder.trim().is_empty()).then(|| d.working_folder.clone()),
                                                        harness: (!d.harness.trim().is_empty()).then(|| d.harness.clone()),
                                                        core_mission: Some(d.core_mission.clone()),
                                                        standing_rules: Some(d.standing_rules.clone()),
                                                    }
                                                } else {
                                                    HierarchyProposalOpDto::CreateSubordinate {
                                                        temp_id: "manual_new".into(),
                                                        name: d.name.clone(),
                                                        role: (!d.role.trim().is_empty()).then(|| d.role.clone()),
                                                        parent: d.parent.clone(),
                                                        working_folder: (!d.working_folder.trim().is_empty()).then(|| d.working_folder.clone()),
                                                        harness: (!d.harness.trim().is_empty()).then(|| d.harness.clone()),
                                                        core_mission: d.core_mission.clone(),
                                                        standing_rules: d.standing_rules.clone(),
                                                    }
                                                };
                                                let ack = d.ack_wider;
                                                spawn(async move {
                                                    error_msg.set(None);
                                                    match hierarchy_api::apply_manual_op(&op, ack).await {
                                                        Ok(_) => {
                                                            status_msg.set(Some(if d.mode == "edit" {
                                                                "Starter prompt saved (applies on next Roll).".into()
                                                            } else {
                                                                "Subordinate created as Ready (Unstarted).".into()
                                                            }));
                                                            manual_draft.write().wider_warning = None;
                                                            manual_draft.write().ack_wider = false;
                                                            on_reload.call(());
                                                            roll_ui.bump_refresh();
                                                        }
                                                        Err(e) => {
                                                            if e.code.as_deref() == Some("WIDER_THAN_PARENT_CONFIRM_REQUIRED") {
                                                                manual_draft.write().wider_warning = Some(e.message);
                                                            } else {
                                                                error_msg.set(Some(e.message));
                                                            }
                                                        }
                                                    }
                                                });
                                            },
                                            if draft.mode == "edit" { "Save Starter Prompt" } else { "Create Ready (Unstarted)" }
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

fn format_proposal_decide_error(privacy: &feature_slots::FeaturePrivacyHooks, err: &ApiError) -> String {
    let masked = api::mask_error(privacy, &err.message);
    match err.code.as_deref() {
        Some("STALE_PROPOSAL") => format!("Proposal is out of date — {masked}"),
        Some("MID_MOVE_MAIL_ARRIVED") => {
            format!("New mail arrived while applying — nothing changed. {masked}")
        }
        Some("MAIL_READ_ONLY") => format!("Mail folders are read-only right now — {masked}"),
        Some("PROPOSAL_ALREADY_DECIDED") => "This proposal has already been decided.".to_owned(),
        _ => masked,
    }
}

fn badge_pill_class(badge: &str) -> &'static str {
    match badge {
        "PERMANENT" => {
            "px-1.5 py-0.5 rounded bg-red/20 border border-red/50 text-red text-[10px] font-bold tracking-wide"
        }
        "ALTERS REVIEW GATE" => {
            "px-1.5 py-0.5 rounded bg-red/20 border border-red/60 text-red text-[10px] font-bold tracking-wide"
        }
        "STRICT COMMS OFF" => {
            "px-1.5 py-0.5 rounded bg-orange/20 border border-orange/50 text-orange text-[10px] font-bold tracking-wide"
        }
        "WIDER FOLDER" => {
            "px-1.5 py-0.5 rounded bg-yellow/20 border border-yellow/50 text-yellow text-[10px] font-bold tracking-wide"
        }
        "CROSS-PROJECT" => {
            "px-1.5 py-0.5 rounded bg-orange/20 border border-orange/50 text-orange text-[10px] font-bold tracking-wide"
        }
        _ => {
            "px-1.5 py-0.5 rounded bg-raised border border-line2 text-fg-soft text-[10px] font-semibold tracking-wide"
        }
    }
}

/// Shared Owner Approval Modal rendering Gateway-computed Grouped Roster Approval Cards
/// (`roster_proposals`) alongside any legacy Hierarchy Proposals (`proposals`).
#[component]
pub fn PendingProposalsModal(
    snapshot: Signal<HierarchySnapshotDto>,
    mut open: Signal<bool>,
    on_reload: EventHandler<()>,
    on_status: EventHandler<String>,
    on_error: EventHandler<String>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let mut roll_ui = use_context::<RollUiCtx>();
    let mut submitting_id = use_signal(|| Option::<String>::None);
    let mut modal_error = use_signal(|| Option::<String>::None);
    let mut expanded_places = use_signal(HashSet::<String>::new);

    let snap = snapshot.read().clone();
    let total_pending = snap.total_pending_proposals();
    if !open() || total_pending == 0 {
        return rsx! {};
    }

    let active_agents = snap.agents.clone();
    let name_of = {
        let agents_ref = active_agents.clone();
        move |parent: &ReportsToDto| -> String {
            match parent {
                ReportsToDto::Owner => "Owner (You)".to_owned(),
                ReportsToDto::Unplaced => "Unplaced".to_owned(),
                ReportsToDto::Agent { agent_id } => agents_ref
                    .iter()
                    .find(|a| a.agent_id == *agent_id)
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| agent_id.clone()),
            }
        }
    };

    rsx! {
        div {
            class: "fixed inset-0 z-40 bg-bg/75 backdrop-blur-[2px] grid place-items-center p-5",
            "data-proto-agent-teams-preview": "roster-proposals-modal",
            onclick: move |_| {
                if submitting_id().is_none() {
                    modal_error.set(None);
                    open.set(false);
                }
            },
            div {
                class: "hierarchy-proposal-modal w-full max-w-[820px] max-h-[85vh] rounded-2xl border border-line2 bg-panel shadow-2xl flex flex-col overflow-hidden text-[12px]",
                onclick: move |e| e.stop_propagation(),
                // Modal Header
                div { class: "shrink-0 px-5 py-3.5 border-b border-line flex items-center justify-between gap-3 bg-panel",
                    div {
                        div { class: "text-[14.5px] font-semibold text-fg-strong",
                            if total_pending == 1 {
                                "Review Pending Proposal"
                            } else {
                                "Review Pending Proposals ({total_pending})"
                            }
                        }
                        div { class: "text-[11.5px] text-muted mt-0.5",
                            "Review every proposed change before anything is applied to your roster."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "h-7 w-7 rounded-lg hover:bg-raised text-muted hover:text-fg cursor-pointer text-[15px] disabled:opacity-50",
                        disabled: submitting_id().is_some(),
                        title: "Close",
                        onclick: move |_| {
                            modal_error.set(None);
                            open.set(false);
                        },
                        "×"
                    }
                }

                // Inline Modal Error Banner (409 STALE_PROPOSAL / MID_MOVE_MAIL_ARRIVED / MAIL_READ_ONLY)
                if let Some(err) = modal_error() {
                    div { class: "roster-proposal-error shrink-0 px-5 py-2.5 bg-red/15 border-b border-red/45 text-red text-[12px] flex items-center justify-between gap-3",
                        span { "{err}" }
                        button {
                            r#type: "button",
                            class: "cursor-pointer px-1.5 text-[14px] hover:text-fg-strong",
                            onclick: move |_| modal_error.set(None),
                            "×"
                        }
                    }
                }

                // Scrollable Proposal Cards (min-h-0 required so flex-1 shrinks and scrolls;
                // pb-0 keeps the sticky Approve/Decline footer flush at the bottom with zero gap)
                div { class: "roster-proposal-scroll flex-1 min-h-0 overflow-y-auto px-5 pt-5 pb-0 flex flex-col gap-5",
                    // 1. Unified Agent Roster Proposals (100% Gateway-computed card_view)
                    for prop in snap.roster_proposals.iter() {
                        {
                            let cv = &prop.card_view;
                            let risk = &cv.risk;
                            let pid = prop.proposal_id.clone();
                            let pid_toggle = pid.clone();
                            let pid_dec = pid.clone();
                            let dig_dec = prop.digest.clone();
                            let pid_app = pid.clone();
                            let dig_app = prop.digest.clone();
                            let short_dig: String = prop.digest.chars().take(12).collect();
                            let is_submitting = submitting_id().as_deref() == Some(pid.as_str());
                            let any_submitting = submitting_id().is_some();
                            let places_expanded = expanded_places.read().contains(&pid);

                            let title_text = if !cv.summary_untrusted.is_empty() {
                                privacy.text(&cv.summary_untrusted)
                            } else if !prop.summary.is_empty() {
                                privacy.text(&prop.summary)
                            } else {
                                "Proposed roster update".to_owned()
                            };
                            let draft_badge = if !cv.summary_badge.is_empty() {
                                cv.summary_badge.clone()
                            } else {
                                "Agent-drafted".to_owned()
                            };
                            let req_name = if !cv.requester_name.is_empty() {
                                privacy.text(&cv.requester_name)
                            } else {
                                privacy.text(&prop.requester_agent_id)
                            };
                            let role_label = match prop.session_role.as_str() {
                                "team_management" => Some("Team Management"),
                                "operations" => Some("Operations"),
                                _ => None,
                            };

                            let show_gate_banner = risk.alters_review_gates
                                || !cv.review_gate_warnings.is_empty();

                            // Partition Gateway rows strictly by Gateway `row.group` (never re-derive client-side)
                            let high_risk_rows: Vec<&RosterCardOpRowDto> =
                                cv.rows.iter().filter(|r| r.group == "high_risk").collect();
                            let convert_rows: Vec<&RosterCardOpRowDto> =
                                cv.rows.iter().filter(|r| r.group == "convert").collect();
                            let other_rows: Vec<&RosterCardOpRowDto> = cv
                                .rows
                                .iter()
                                .filter(|r| {
                                    r.group != "high_risk"
                                        && r.group != "convert"
                                        && r.group != "place"
                                })
                                .collect();
                            let place_rows: Vec<&RosterCardOpRowDto> =
                                cv.rows.iter().filter(|r| r.group == "place").collect();

                            // In Structural placements: ONLY `row.collapsible == true` may fold when
                            // Gateway `card_view.foldable_place_count > 6`. Non-collapsible rows stay always visible.
                            let non_collapsible_places: Vec<&RosterCardOpRowDto> = place_rows
                                .iter()
                                .copied()
                                .filter(|r| !r.collapsible)
                                .collect();
                            let foldable_places: Vec<&RosterCardOpRowDto> = place_rows
                                .iter()
                                .copied()
                                .filter(|r| r.collapsible)
                                .collect();
                            let can_fold_places =
                                cv.foldable_place_count > 6 && foldable_places.len() > 3;
                            let visible_foldable_places: Vec<&RosterCardOpRowDto> =
                                if can_fold_places && !places_expanded {
                                    foldable_places.iter().copied().take(3).collect()
                                } else {
                                    foldable_places.clone()
                                };

                            let calm_confirm_ok =
                                risk.chats_started == 0 && risk.private_projects_touched == 0;
                            let remaining_after_decide = total_pending;

                            rsx! {
                                div {
                                    key: "{prop.proposal_id}",
                                    class: "roster-approval-card shrink-0 rounded-2xl border border-line2 bg-card shadow-lg flex flex-col",
                                    "data-roster-proposal-id": "{prop.proposal_id}",

                                    // Card Header: Title + Agent-drafted + All-or-nothing batch (short digest in tooltip ONLY)
                                    div { class: "px-4 py-3.5 rounded-t-2xl border-b border-line bg-panel/75 flex flex-col gap-2",
                                        div { class: "flex items-start justify-between gap-3 flex-wrap",
                                            div { class: "text-[14px] font-semibold text-fg-strong leading-snug min-w-0 flex-1",
                                                "{title_text}"
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0 flex-wrap",
                                                span {
                                                    class: "px-2 py-0.5 rounded-full bg-raised border border-line2 text-muted text-[10.5px] font-medium",
                                                    "{draft_badge}"
                                                }
                                                span {
                                                    class: "px-2 py-0.5 rounded-full bg-blue/10 border border-blue/25 text-blue text-[10.5px] font-medium",
                                                    title: "Verified batch fingerprint: {short_dig}",
                                                    "All-or-nothing batch"
                                                }
                                            }
                                        }
                                        div { class: "text-[11.5px] text-muted flex items-center gap-2 flex-wrap",
                                            span {
                                                "Proposed by "
                                                strong { class: "text-fg-strong font-medium", "{req_name}" }
                                            }
                                            if cv.requester_is_primary {
                                                span { class: "px-1.5 py-0.5 rounded bg-purple/15 text-purple text-[10px] font-semibold",
                                                    "Primary Agent"
                                                }
                                            }
                                            if let Some(rl) = role_label {
                                                span { class: "px-1.5 py-0.5 rounded bg-raised text-fg-dim text-[10px]",
                                                    "{rl}"
                                                }
                                            }
                                        }
                                    }

                                    // 1-Line Risk Summary Strip (100% Gateway card_view.risk counts)
                                    div {
                                        class: "roster-risk-strip px-4 py-2.5 border-b border-line bg-bg/55 flex flex-wrap items-center gap-1.5 text-[11px]",
                                        "data-total-ops": "{risk.total_ops}",
                                        span { class: "px-2 py-0.5 rounded-md bg-raised border border-line2 text-fg-strong font-semibold tabular-nums",
                                            if risk.total_ops == 1 {
                                                "1 change"
                                            } else {
                                                "{risk.total_ops} changes"
                                            }
                                        }
                                        if risk.adopts_unplaced_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-cyan/10 border border-cyan/30 text-cyan font-medium tabular-nums",
                                                "{risk.adopts_unplaced_count} unplaced adopted"
                                            }
                                        }
                                        if risk.converts_live_chats_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-purple/12 border border-purple/35 text-purple font-medium tabular-nums",
                                                if risk.converts_live_chats_count == 1 {
                                                    "1 live chat converted"
                                                } else {
                                                    "{risk.converts_live_chats_count} live chats converted"
                                                }
                                            }
                                        }
                                        if risk.permanent_ops_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-red/15 border border-red/45 text-red font-semibold tabular-nums",
                                                "{risk.permanent_ops_count} permanent"
                                            }
                                        }
                                        if risk.wider_folder_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-yellow/15 border border-yellow/45 text-yellow font-semibold tabular-nums",
                                                if risk.wider_folder_count == 1 {
                                                    "1 wider folder"
                                                } else {
                                                    "{risk.wider_folder_count} wider folders"
                                                }
                                            }
                                        }
                                        if risk.cross_project_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-orange/15 border border-orange/45 text-orange font-semibold tabular-nums",
                                                "{risk.cross_project_count} cross-project"
                                            }
                                        }
                                        if risk.strict_comms_off_count > 0 {
                                            span { class: "px-2 py-0.5 rounded-md bg-orange/15 border border-orange/45 text-orange font-semibold tabular-nums",
                                                "{risk.strict_comms_off_count} strict comms off"
                                            }
                                        }
                                        span {
                                            class: if calm_confirm_ok {
                                                "ml-auto px-2 py-0.5 rounded-md bg-green/10 border border-green/30 text-green font-medium tabular-nums"
                                            } else {
                                                "ml-auto px-2 py-0.5 rounded-md bg-yellow/15 border border-yellow/45 text-yellow font-semibold tabular-nums"
                                            },
                                            "{risk.chats_started} chats started · {risk.private_projects_touched} Private Projects touched"
                                        }
                                    }

                                    // Card Body: Uncollapsible Coral Warning Banner + Grouped Sections
                                    div { class: "p-4 flex flex-col gap-4",
                                        // Uncollapsible Coral Warning Banner for Review Gate changes
                                        if show_gate_banner {
                                            div {
                                                class: "roster-review-gate-banner rounded-xl border border-red/60 bg-red/12 px-3.5 py-3 flex flex-col gap-1.5",
                                                "data-review-gate-banner": "true",
                                                div { class: "flex items-center gap-2 text-[12px] font-semibold text-red",
                                                    span { class: "size-2 rounded-full bg-red shrink-0" }
                                                    span { "Review gate warning — requires your explicit approval" }
                                                }
                                                if cv.review_gate_warnings.is_empty() {
                                                    div { class: "text-[11.5px] text-fg-strong pl-4",
                                                        "This batch modifies a protected review gate."
                                                    }
                                                } else {
                                                    div { class: "flex flex-col gap-1 pl-4 text-[11.5px] text-fg-strong leading-relaxed",
                                                        for w in cv.review_gate_warnings.iter() {
                                                            div { class: "flex items-start gap-1.5",
                                                                span { class: "text-red shrink-0", "•" }
                                                                span { "{privacy.text(w)}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Clean General Warnings (when present)
                                        if !cv.warnings.is_empty() {
                                            div {
                                                class: "roster-general-warnings rounded-xl border border-yellow/45 bg-yellow/10 px-3.5 py-2.5 flex flex-col gap-1 text-[11.5px] text-yellow",
                                                div { class: "font-semibold", "Heads up" }
                                                for w in cv.warnings.iter() {
                                                    div { "• {privacy.text(w)}" }
                                                }
                                            }
                                        }

                                        // Section 1: Needs careful review (high_risk — always expanded, never collapsible)
                                        if !high_risk_rows.is_empty() {
                                            div {
                                                class: "roster-group-high-risk flex flex-col gap-2",
                                                "data-group": "high_risk",
                                                div { class: "flex items-center gap-2 text-[11.5px] font-semibold text-red",
                                                    span { class: "size-2 rounded-full bg-red shrink-0" }
                                                    span { "Needs careful review" }
                                                    span { class: "px-1.5 py-0.2 rounded-full bg-red/15 text-red text-[10.5px] tabular-nums",
                                                        "{high_risk_rows.len()}"
                                                    }
                                                }
                                                for row in high_risk_rows {
                                                    RosterOpRowView {
                                                        key: "hr-{row.index}",
                                                        row: row.clone(),
                                                        tone: "high_risk",
                                                    }
                                                }
                                            }
                                        }

                                        // Section 2: Chats converting to agents (convert — always expanded, never collapsible)
                                        if !convert_rows.is_empty() {
                                            div {
                                                class: "roster-group-convert flex flex-col gap-2",
                                                "data-group": "convert",
                                                div { class: "flex items-center gap-2 text-[11.5px] font-semibold text-purple",
                                                    span { class: "size-2 rounded-full bg-purple shrink-0" }
                                                    span { "Chats converting to agents" }
                                                    span { class: "px-1.5 py-0.2 rounded-full bg-purple/15 text-purple text-[10.5px] tabular-nums",
                                                        "{convert_rows.len()}"
                                                    }
                                                }
                                                for row in convert_rows {
                                                    RosterOpRowView {
                                                        key: "cv-{row.index}",
                                                        row: row.clone(),
                                                        tone: "convert",
                                                    }
                                                }
                                            }
                                        }

                                        // Section 3: Agent & team edits (other — always expanded, never collapsible)
                                        if !other_rows.is_empty() {
                                            div {
                                                class: "roster-group-other flex flex-col gap-2",
                                                "data-group": "other",
                                                div { class: "flex items-center gap-2 text-[11.5px] font-semibold text-blue",
                                                    span { class: "size-2 rounded-full bg-blue shrink-0" }
                                                    span { "Agent & team edits" }
                                                    span { class: "px-1.5 py-0.2 rounded-full bg-blue/15 text-blue text-[10.5px] tabular-nums",
                                                        "{other_rows.len()}"
                                                    }
                                                }
                                                for row in other_rows {
                                                    RosterOpRowView {
                                                        key: "ot-{row.index}",
                                                        row: row.clone(),
                                                        tone: "other",
                                                    }
                                                }
                                            }
                                        }

                                        // Section 4: Structural placements (place — ONLY collapsible==true rows fold when foldable_place_count > 6)
                                        if !place_rows.is_empty() {
                                            div {
                                                class: "roster-group-place flex flex-col gap-2",
                                                "data-group": "place",
                                                "data-foldable-count": "{cv.foldable_place_count}",
                                                "data-expanded": if places_expanded { "yes" } else { "no" },
                                                div { class: "flex items-center gap-2 text-[11.5px] font-semibold text-fg-soft",
                                                    span { class: "size-2 rounded-full bg-cyan shrink-0" }
                                                    span { "Structural placements" }
                                                    span { class: "px-1.5 py-0.2 rounded-full bg-raised text-muted text-[10.5px] tabular-nums",
                                                        "{place_rows.len()}"
                                                    }
                                                }
                                                // Any non-collapsible placement row stays always visible
                                                for row in non_collapsible_places {
                                                    RosterOpRowView {
                                                        key: "pl-pinned-{row.index}",
                                                        row: row.clone(),
                                                        tone: "place",
                                                    }
                                                }
                                                // Foldable pure structural placement rows
                                                for row in visible_foldable_places {
                                                    RosterOpRowView {
                                                        key: "pl-{row.index}",
                                                        row: row.clone(),
                                                        tone: "place",
                                                    }
                                                }
                                                if can_fold_places {
                                                    button {
                                                        r#type: "button",
                                                        class: "roster-toggle-placements-btn self-start h-7 px-3 rounded-lg border border-line2 bg-panel text-blue hover:border-blue hover:bg-blue/10 text-[11.5px] font-medium cursor-pointer flex items-center gap-1.5",
                                                        onclick: move |_| {
                                                            let mut set = expanded_places.write();
                                                            if set.contains(&pid_toggle) {
                                                                set.remove(&pid_toggle);
                                                            } else {
                                                                set.insert(pid_toggle.clone());
                                                            }
                                                        },
                                                        if places_expanded {
                                                            span { "Collapse placements" }
                                                            span { class: "text-[10px]", "▴" }
                                                        } else {
                                                            span { "Show all {cv.foldable_place_count} placements" }
                                                            span { class: "text-[10px]", "▾" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Plain-English Sticky Footer + Decline / Approve & Apply buttons
                                    div { class: "roster-proposal-footer sticky bottom-0 z-20 px-4 py-3 rounded-b-2xl border-t border-line bg-panel shadow-[0_-6px_16px_rgba(0,0,0,0.3)] flex flex-wrap items-center justify-between gap-3",
                                        div { class: "text-[11px] text-muted flex-1 min-w-[220px] leading-snug",
                                            "Applied all-or-nothing. Re-checks folders and Private Project boundaries when you click Approve."
                                        }
                                        div { class: "flex items-center gap-2 shrink-0",
                                            button {
                                                r#type: "button",
                                                class: "roster-proposal-decline-btn h-8 px-3.5 rounded-lg border border-red/50 bg-red/10 text-red font-medium text-[12px] cursor-pointer hover:bg-red/20 disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: any_submitting,
                                                onclick: move |_| {
                                                    let pid = pid_dec.clone();
                                                    let dig = dig_dec.clone();
                                                    submitting_id.set(Some(pid.clone()));
                                                    modal_error.set(None);
                                                    spawn(async move {
                                                        match hierarchy_api::decide_roster_proposal(&pid, "decline", &dig).await {
                                                            Ok(_) => {
                                                                submitting_id.set(None);
                                                                on_status.call("Proposal declined.".into());
                                                                on_reload.call(());
                                                                roll_ui.bump_refresh();
                                                                if remaining_after_decide <= 1 {
                                                                    open.set(false);
                                                                }
                                                            }
                                                            Err(e) => {
                                                                let msg = format_proposal_decide_error(&privacy, &e);
                                                                submitting_id.set(None);
                                                                modal_error.set(Some(msg.clone()));
                                                                on_error.call(msg);
                                                                on_reload.call(());
                                                            }
                                                        }
                                                    });
                                                },
                                                if is_submitting { "Working…" } else { "Decline" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "roster-proposal-approve-btn h-8 px-4 rounded-lg bg-green text-accent-ink font-semibold text-[12px] cursor-pointer hover:brightness-110 disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: any_submitting,
                                                onclick: move |_| {
                                                    let pid = pid_app.clone();
                                                    let dig = dig_app.clone();
                                                    submitting_id.set(Some(pid.clone()));
                                                    modal_error.set(None);
                                                    spawn(async move {
                                                        match hierarchy_api::decide_roster_proposal(&pid, "approve", &dig).await {
                                                            Ok(_) => {
                                                                submitting_id.set(None);
                                                                on_status.call("Proposal approved and applied.".into());
                                                                on_reload.call(());
                                                                roll_ui.bump_refresh();
                                                                if remaining_after_decide <= 1 {
                                                                    open.set(false);
                                                                }
                                                            }
                                                            Err(e) => {
                                                                let msg = format_proposal_decide_error(&privacy, &e);
                                                                submitting_id.set(None);
                                                                modal_error.set(Some(msg.clone()));
                                                                on_error.call(msg);
                                                                on_reload.call(());
                                                            }
                                                        }
                                                    });
                                                },
                                                if is_submitting { "Applying…" } else { "Approve & Apply" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // 2. Legacy Hierarchy Proposals (retained seamlessly for backward compatibility)
                    for prop in snap.proposals.iter() {
                        {
                            let req_name = active_agents
                                .iter()
                                .find(|a| a.agent_id == prop.requester_agent_id)
                                .map(|a| privacy.text(&a.name))
                                .unwrap_or_else(|| privacy.text(&prop.requester_agent_id));
                            let role_badge = if prop.session_role == "team_management" {
                                "Team Management"
                            } else {
                                "Operations"
                            };
                            let pid_app = prop.proposal_id.clone();
                            let dig_app = prop.digest.clone();
                            let pid_dec = prop.proposal_id.clone();
                            let dig_dec = prop.digest.clone();
                            let short_dig: String = prop.digest.chars().take(12).collect();
                            let any_submitting = submitting_id().is_some();
                            let is_submitting =
                                submitting_id().as_deref() == Some(prop.proposal_id.as_str());
                            let remaining_after_decide = total_pending;
                            rsx! {
                                div {
                                    key: "{prop.proposal_id}",
                                    class: "rounded-xl border border-line2 bg-bg/70 p-4 flex flex-col gap-3",
                                    div { class: "flex items-start justify-between gap-3",
                                        div {
                                            div { class: "text-[13px] font-semibold text-fg-strong", "{privacy.text(&prop.summary)}" }
                                            div { class: "text-[11px] text-muted mt-0.5 flex items-center gap-2 flex-wrap",
                                                span { "Proposed by " strong { class: "text-fg", "{req_name}" } }
                                                span { class: "px-1.5 py-0.5 rounded bg-blue/15 text-blue text-[10.5px]", "{role_badge}" }
                                                span {
                                                    class: "px-1.5 py-0.5 rounded bg-raised text-muted text-[10.5px]",
                                                    title: "Verified batch fingerprint: {short_dig}",
                                                    "All-or-nothing batch"
                                                }
                                            }
                                        }
                                    }
                                    if !prop.wider_than_parent_warnings.is_empty() {
                                        div { class: "rounded-lg border border-yellow/60 bg-yellow/10 px-3 py-2 text-[11.5px] text-yellow flex flex-col gap-0.5",
                                            div { class: "font-semibold", "Wider than immediate parent" }
                                            for w in prop.wider_than_parent_warnings.iter() {
                                                div { "• {privacy.text(w)}" }
                                            }
                                        }
                                    }
                                    div { class: "flex flex-col gap-2",
                                        for (idx, op) in prop.ops.iter().enumerate() {
                                            match op {
                                                HierarchyProposalOpDto::CreateSubordinate {
                                                    name, role, parent, working_folder, harness, core_mission, standing_rules, ..
                                                } => rsx! {
                                                    div { key: "op-{idx}", class: "rounded-lg border border-green/35 bg-green/5 p-3 flex flex-col gap-1.5",
                                                        div { class: "flex items-center gap-2 font-semibold text-fg-strong",
                                                            span { class: "px-1.5 py-0.5 rounded bg-green/20 text-green text-[10px]", "NEW READY (UNSTARTED)" }
                                                            span { "{privacy.text(name)}" }
                                                            if let Some(r) = role { span { class: "text-muted font-normal", "· {privacy.text(r)}" } }
                                                        }
                                                        div { class: "text-[11px] text-muted",
                                                            "Reports to: {name_of(parent)} · Harness: {harness.as_deref().unwrap_or(\"inherit\")} · Folder: {working_folder.as_deref().unwrap_or(\"inherit\")}"
                                                        }
                                                        if !core_mission.is_empty() {
                                                            div { class: "text-[11px]",
                                                                span { class: "text-faint font-semibold", "Core Mission: " }
                                                                span { class: "whitespace-pre-wrap text-fg", "{privacy.text(core_mission)}" }
                                                            }
                                                        }
                                                        if !standing_rules.is_empty() {
                                                            div { class: "text-[11px]",
                                                                span { class: "text-faint font-semibold", "Standing Rules: " }
                                                                span { class: "whitespace-pre-wrap text-fg", "{privacy.text(standing_rules)}" }
                                                            }
                                                        }
                                                    }
                                                },
                                                HierarchyProposalOpDto::UpdateSubordinate {
                                                    agent_id, name, role, working_folder, harness, core_mission, standing_rules
                                                } => rsx! {
                                                    div { key: "op-{idx}", class: "rounded-lg border border-blue/35 bg-blue/5 p-3 flex flex-col gap-1.5",
                                                        div { class: "flex items-center gap-2 font-semibold text-fg-strong",
                                                            span { class: "px-1.5 py-0.5 rounded bg-blue/20 text-blue text-[10px]", "UPDATE STARTER PROMPT" }
                                                            span { "{agent_id}" }
                                                            if let Some(n) = name { span { "-> {privacy.text(n)}" } }
                                                        }
                                                        if let Some(r) = role { div { class: "text-[11px]", "Role: {privacy.text(r)}" } }
                                                        if let Some(h) = harness { div { class: "text-[11px]", "Harness: {h}" } }
                                                        if let Some(f) = working_folder { div { class: "text-[11px] font-mono", "Folder: {privacy.text(f)}" } }
                                                        if let Some(m) = core_mission {
                                                            div { class: "text-[11px]",
                                                                span { class: "text-faint font-semibold", "Core Mission: " }
                                                                span { class: "whitespace-pre-wrap text-fg", "{privacy.text(m)}" }
                                                            }
                                                        }
                                                        if let Some(s) = standing_rules {
                                                            div { class: "text-[11px]",
                                                                span { class: "text-faint font-semibold", "Standing Rules: " }
                                                                span { class: "whitespace-pre-wrap text-fg", "{privacy.text(s)}" }
                                                            }
                                                        }
                                                    }
                                                },
                                                HierarchyProposalOpDto::ReparentSubordinate { agent_id, new_parent } => rsx! {
                                                    div { key: "op-{idx}", class: "rounded-lg border border-purple/35 bg-purple/5 p-3 flex items-center gap-2",
                                                        span { class: "px-1.5 py-0.5 rounded bg-purple/20 text-purple text-[10px] font-semibold", "REPARENT" }
                                                        span { "{agent_id} -> {name_of(new_parent)}" }
                                                    }
                                                },
                                            }
                                        }
                                    }
                                    div { class: "flex items-center justify-end gap-2 pt-1",
                                        button {
                                            r#type: "button",
                                            class: "h-7 px-3 rounded-lg border border-red/50 bg-red/10 text-red font-medium cursor-pointer hover:bg-red/20 disabled:opacity-50",
                                            disabled: any_submitting,
                                            onclick: move |_| {
                                                let pid = pid_dec.clone();
                                                let dig = dig_dec.clone();
                                                submitting_id.set(Some(pid.clone()));
                                                modal_error.set(None);
                                                spawn(async move {
                                                    match hierarchy_api::decide_hierarchy_proposal(&pid, "decline", &dig).await {
                                                        Ok(_) => {
                                                            submitting_id.set(None);
                                                            on_status.call("Proposal declined.".into());
                                                            on_reload.call(());
                                                            if remaining_after_decide <= 1 {
                                                                open.set(false);
                                                            }
                                                        }
                                                        Err(e) => {
                                                            let msg = format_proposal_decide_error(&privacy, &e);
                                                            submitting_id.set(None);
                                                            modal_error.set(Some(msg.clone()));
                                                            on_error.call(msg);
                                                            on_reload.call(());
                                                        }
                                                    }
                                                });
                                            },
                                            if is_submitting { "Working…" } else { "Decline" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "h-7 px-3.5 rounded-lg bg-green text-accent-ink font-semibold cursor-pointer hover:brightness-110 disabled:opacity-50",
                                            disabled: any_submitting,
                                            onclick: move |_| {
                                                let pid = pid_app.clone();
                                                let dig = dig_app.clone();
                                                submitting_id.set(Some(pid.clone()));
                                                modal_error.set(None);
                                                spawn(async move {
                                                    match hierarchy_api::decide_hierarchy_proposal(&pid, "approve", &dig).await {
                                                        Ok(_) => {
                                                            submitting_id.set(None);
                                                            on_status.call("Proposal approved and applied.".into());
                                                            on_reload.call(());
                                                            roll_ui.bump_refresh();
                                                            if remaining_after_decide <= 1 {
                                                                open.set(false);
                                                            }
                                                        }
                                                        Err(e) => {
                                                            let msg = format_proposal_decide_error(&privacy, &e);
                                                            submitting_id.set(None);
                                                            modal_error.set(Some(msg.clone()));
                                                            on_error.call(msg);
                                                            on_reload.call(());
                                                        }
                                                    }
                                                });
                                            },
                                            if is_submitting { "Applying…" } else { "Approve & Apply" }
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
fn RosterOpRowView(row: RosterCardOpRowDto, tone: &'static str) -> Element {
    let privacy = crate::features::privacy_hooks();
    let is_compact_place = tone == "place"
        && row.badges.is_empty()
        && (row.diffs.is_empty()
            || (row.diffs.len() == 1 && row.diffs[0].field == "Reports To"));
    let row_box_cls = match tone {
        "high_risk" => "roster-op-row rounded-xl border border-red/35 bg-red/[0.04] px-3.5 py-2.5 flex flex-col gap-1.5",
        "convert" => "roster-op-row rounded-xl border border-purple/35 bg-purple/[0.05] px-3.5 py-2.5 flex flex-col gap-1.5",
        "other" => "roster-op-row rounded-xl border border-blue/30 bg-bg/65 px-3.5 py-2.5 flex flex-col gap-1.5",
        _ => if is_compact_place {
            "roster-op-row rounded-lg border border-line bg-bg/55 px-3 py-1.5 flex items-center justify-between gap-3 flex-wrap"
        } else {
            "roster-op-row rounded-xl border border-line bg-bg/55 px-3.5 py-2 flex flex-col gap-1"
        },
    };
    let action_badge_cls = match tone {
        "high_risk" => "px-2 py-0.5 rounded-md bg-red/15 text-red text-[10.5px] font-semibold shrink-0",
        "convert" => "px-2 py-0.5 rounded-md bg-purple/18 text-purple text-[10.5px] font-semibold shrink-0",
        "other" => "px-2 py-0.5 rounded-md bg-blue/15 text-blue text-[10.5px] font-semibold shrink-0",
        _ => "px-2 py-0.5 rounded-md bg-raised text-fg-soft text-[10.5px] font-semibold shrink-0",
    };

    if is_compact_place {
        return rsx! {
            div {
                class: "{row_box_cls}",
                "data-op-index": "{row.index}",
                "data-collapsible": if row.collapsible { "yes" } else { "no" },
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "{action_badge_cls}", "{row.action_label}" }
                    span { class: "font-semibold text-[12px] text-fg-strong truncate", "{privacy.text(&row.target_label)}" }
                }
                if !row.detail.is_empty() {
                    span { class: "text-[11.5px] text-muted shrink-0",
                        "{privacy.text(&row.detail)}"
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "{row_box_cls}",
            "data-op-index": "{row.index}",
            "data-collapsible": if row.collapsible { "yes" } else { "no" },
            div { class: "flex items-center gap-2 flex-wrap",
                span { class: "{action_badge_cls}", "{row.action_label}" }
                span { class: "font-semibold text-[12.5px] text-fg-strong", "{privacy.text(&row.target_label)}" }
                for badge in row.badges.iter() {
                    span {
                        key: "b-{row.index}-{badge}",
                        class: "{badge_pill_class(badge)}",
                        "{badge}"
                    }
                }
            }
            if !row.detail.is_empty() {
                div { class: "text-[11.5px] text-fg-soft leading-relaxed",
                    "{privacy.text(&row.detail)}"
                }
            }
            if !row.diffs.is_empty() {
                div { class: "mt-1 rounded-lg border border-line bg-panel/75 px-3 py-2 flex flex-col gap-1.5 text-[11px]",
                    for (d_idx, diff) in row.diffs.iter().enumerate() {
                        {
                            let before_masked = privacy.text(&diff.before);
                            let after_masked = privacy.text(&diff.after);
                            let is_multiline = before_masked.contains('\n')
                                || after_masked.contains('\n')
                                || before_masked.len() > 80
                                || after_masked.len() > 80;
                            rsx! {
                                div { key: "d-{row.index}-{d_idx}", class: "flex flex-col gap-0.5",
                                    if before_masked.is_empty() {
                                        div { class: "flex items-start gap-2",
                                            span { class: "text-faint font-semibold shrink-0", "{diff.field}:" }
                                            span { class: "whitespace-pre-wrap break-words text-fg", "{after_masked}" }
                                        }
                                    } else if is_multiline {
                                        div { class: "text-faint font-semibold", "{diff.field}" }
                                        div { class: "rounded bg-diff-del text-diff-del-ink px-2 py-1 whitespace-pre-wrap break-words",
                                            "- {before_masked}"
                                        }
                                        div { class: "rounded bg-diff-add text-diff-add-ink px-2 py-1 whitespace-pre-wrap break-words",
                                            "+ {after_masked}"
                                        }
                                    } else {
                                        div { class: "flex items-baseline gap-1.5 flex-wrap",
                                            span { class: "text-faint font-semibold shrink-0", "{diff.field}:" }
                                            span { class: "text-muted line-through break-words", "{before_masked}" }
                                            span { class: "text-faint", "→" }
                                            span { class: "text-fg-strong break-words", "{after_masked}" }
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
fn HierarchyBranch(
    node: HierarchyAgentDto,
    children_map: BTreeMap<String, Vec<HierarchyAgentDto>>,
    selected_id: Option<String>,
    focus_set: Option<HashSet<String>>,
    space_held: bool,
    on_select: EventHandler<String>,
    on_open_tm: EventHandler<String>,
    on_drag_start: EventHandler<String>,
    on_drop_onto: EventHandler<String>,
) -> Element {
    let privacy = crate::features::privacy_hooks();
    let kids = children_map.get(&node.agent_id).cloned().unwrap_or_default();
    let is_sel = selected_id.as_deref() == Some(node.agent_id.as_str());
    let is_dimmed = focus_set
        .as_ref()
        .is_some_and(|set| !set.contains(&node.agent_id));
    let aid_click = node.agent_id.clone();
    let aid_tm = node.agent_id.clone();
    let aid_drag = node.agent_id.clone();
    let aid_drop = node.agent_id.clone();

    let border_cls = if is_sel {
        "border-blue ring-1 ring-blue/40"
    } else if node.is_primary {
        "border-purple/60"
    } else if node.wider_than_parent {
        "border-yellow/60"
    } else {
        "border-line2 hover:border-blue/60"
    };
    let dim_cls = if is_dimmed { "opacity-35" } else { "opacity-100" };
    let dot_cls = if node.active_session_id.is_none() {
        "size-2 rounded-full bg-muted shrink-0"
    } else if node.is_running {
        "size-2 rounded-full bg-green shrink-0"
    } else {
        "size-2 rounded-full bg-blue shrink-0"
    };

    rsx! {
        div { class: "hierarchy-branch flex flex-col items-center",
            // Unified 240px Agent Node Card
            div {
                class: "hierarchy-node-card w-[240px] shrink-0 rounded-xl border bg-panel p-3 shadow-md transition-opacity cursor-pointer select-none {border_cls} {dim_cls}",
                draggable: if space_held { "false" } else { "true" },
                "data-agent-id": "{node.agent_id}",
                "data-primary": if node.is_primary { "yes" } else { "no" },
                "data-dimmed": if is_dimmed { "yes" } else { "no" },
                onpointerdown: move |e: PointerEvent| {
                    // Let middle-mouse drag and Space+left-drag bubble to the canvas pan handler,
                    // while preserving normal left-click selection and HTML5 drag-to-reparent.
                    if e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Primary) && !space_held {
                        e.stop_propagation();
                    }
                },
                ondragstart: move |_| on_drag_start.call(aid_drag.clone()),
                ondragover: move |e| e.prevent_default(),
                ondrop: move |e| {
                    e.prevent_default();
                    e.stop_propagation();
                    on_drop_onto.call(aid_drop.clone());
                },
                onclick: move |e| {
                    e.stop_propagation();
                    on_select.call(aid_click.clone());
                },
                div { class: "flex items-center gap-2",
                    span { class: "{dot_cls}" }
                    span { class: "font-semibold text-[13px] text-fg-strong truncate flex-1", "{privacy.text(&node.name)}" }
                    if node.is_primary {
                        span { class: "shrink-0 px-1.5 py-0.5 rounded bg-purple/20 text-purple text-[9.5px] font-bold tracking-wide", "DIGITAL TWIN" }
                    } else if node.direct_report_count > 0 {
                        span { class: "shrink-0 px-1.5 py-0.5 rounded bg-blue/15 text-blue text-[10px] font-semibold tabular-nums", "{node.direct_report_count} direct" }
                    }
                }
                div { class: "mt-1 flex items-center gap-1.5 text-[11px] text-muted truncate",
                    span { class: "truncate", "{node.role.as_deref().unwrap_or(\"Agent\")}" }
                    if let Some(ref p) = node.default_provider {
                        span { "·" }
                        span { class: "font-mono text-[10.5px]", "{p}" }
                    }
                }
                div { class: "mt-2 flex items-center justify-between gap-1.5",
                    if node.active_session_id.is_none() {
                        span { class: "px-1.5 py-0.5 rounded bg-raised text-muted text-[10px]", "Ready (Unstarted)" }
                    } else if node.wider_than_parent {
                        span { class: "px-1.5 py-0.5 rounded bg-yellow/15 text-yellow text-[10px] font-medium", "Wider than parent" }
                    } else {
                        span { class: "text-[10.5px] text-faint font-mono truncate", "{node.folder.as_deref().map(short_folder_name).unwrap_or_default()}" }
                    }
                    button {
                        r#type: "button",
                        class: "h-6 px-2 rounded-md border border-line2 bg-bg text-[10.5px] text-fg hover:border-blue hover:text-blue cursor-pointer shrink-0",
                        onclick: move |e| {
                            e.stop_propagation();
                            on_open_tm.call(aid_tm.clone());
                        },
                        "✦ Team Mgmt"
                    }
                }
            }

            if !kids.is_empty() {
                {
                    let all_leaves = kids.iter().all(|k| {
                        children_map
                            .get(&k.agent_id)
                            .is_none_or(|sub| sub.is_empty())
                    });
                    if all_leaves && kids.len() >= 2 {
                        let stack_cls = if kids.len() >= 6 {
                            "hierarchy-leaf-stack grid grid-cols-2 gap-2.5 pl-3.5 pt-2 border-l-2 border-blue/30"
                        } else {
                            "hierarchy-leaf-stack flex flex-col gap-2.5 pl-3.5 pt-2 border-l-2 border-blue/30"
                        };
                        rsx! {
                            div { class: "w-[1.5px] h-4 bg-blue/35" }
                            div { class: "{stack_cls}",
                                for kid in kids {
                                    HierarchyBranch {
                                        key: "{kid.agent_id}",
                                        node: kid,
                                        children_map: children_map.clone(),
                                        selected_id: selected_id.clone(),
                                        focus_set: focus_set.clone(),
                                        space_held,
                                        on_select,
                                        on_open_tm,
                                        on_drag_start,
                                        on_drop_onto,
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            div { class: "w-[1.5px] h-5 bg-blue/35" }
                            div { class: "hierarchy-sub-row relative flex items-start justify-center gap-5 pt-3 border-t border-blue/30",
                                for kid in kids {
                                    HierarchyBranch {
                                        key: "{kid.agent_id}",
                                        node: kid,
                                        children_map: children_map.clone(),
                                        selected_id: selected_id.clone(),
                                        focus_set: focus_set.clone(),
                                        space_held,
                                        on_select,
                                        on_open_tm,
                                        on_drag_start,
                                        on_drop_onto,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_viewport_scales_and_centers_wide_40_node_tree() {
        let (s, x, y) = compute_fit_viewport(1200.0, 780.0, 4800.0, 900.0);
        assert!(s >= MIN_TREE_SCALE && s <= 1.0, "scale={s}");
        let fitted_w = 4800.0 * s;
        let fitted_h = 900.0 * s;
        assert!(x >= FIT_PAD_X - 1.0, "left edge clipped: x={x}");
        assert!(x + fitted_w <= 1200.0 - FIT_PAD_X + 1.0, "right edge clipped");
        assert!(y >= FIT_PAD_TOP - 1.0, "top edge clipped: y={y}");
        assert!(y + fitted_h <= 780.0 - FIT_PAD_BOTTOM + 1.0, "bottom edge clipped");
    }

    #[test]
    fn scale_at_preserves_world_point_under_cursor() {
        let (old_s, old_x, old_y) = (0.5, 120.0, 40.0);
        let (ax, ay) = (520.0, 310.0);
        let world_x_before = (ax - old_x) / old_s;
        let world_y_before = (ay - old_y) / old_s;
        let (new_s, new_x, new_y) = compute_scale_at(old_s, old_x, old_y, 1.25, ax, ay);
        let screen_x_after = new_x + world_x_before * new_s;
        let screen_y_after = new_y + world_y_before * new_s;
        assert!((screen_x_after - ax).abs() < 1e-6);
        assert!((screen_y_after - ay).abs() < 1e-6);
    }

    #[test]
    fn reset_100_centers_root_horizontally() {
        let (s, x, y) = compute_reset_100(1200.0, 2600.0);
        assert_eq!(s, 1.0);
        assert!((x - (-700.0)).abs() < 1e-6);
        assert_eq!(y, 16.0);
    }
}
