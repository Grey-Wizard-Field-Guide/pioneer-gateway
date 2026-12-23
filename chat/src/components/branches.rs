//! Who did what in the thread (turn 33): the branch line, sub-agent groups, the turn summary and the
//! filter. The layout itself is `crate::lanes` (pure); this draws it.
//!
//! - The supervisor's rows sit on the main line, drawn in its agent's colour, dimmed.
//! - A sub-agent branches off where it started, its steps run indented and tinted on its own lane
//!   with its name on every card, and it merges back at its result. Sub-agents at work together run
//!   as parallel lanes, everyone's steps in the order they happened.
//! - While a sub-agent runs its branch is open with its live output; when it ends it folds to one
//!   line (who, what it found, how many calls, how long). A branch the person opened or closed keeps
//!   that choice (the `sub` fold of its row, as before).
//! - The gutter is drawing only (`pointer-events: none`); below 480 px of pane it gives way to the
//!   tinted strip and the name on each card.

use std::collections::{HashMap, HashSet};

use agent_client_protocol_schema::v1::ToolKind;
use dioxus::prelude::*;
use wire::AgentKind;

use super::{AgentIcon, MessageRow};
use super::lane_gutter::LaneGutter;
use crate::{
    lanegraph::{Dot, GraphNode, GraphRow},
    lanes::{self, Item, PRow, Placed, Slot, Tally},
    model::{ChatIntent, Row, SessionLog, Who, now_ms},
};

/// The four sub-agent colours: violet, teal, pink, ice. None is an agent's or a state's.
pub const SUB_COLOURS: [&str; 4] = ["#bb9af7", "#4fd6be", "#ff9ecf", "#b4f9f8"];

/// An agent's own colour (the main line), as its icon wears it: its entry's.
pub fn agent_colour(kind: AgentKind) -> &'static str {
    crate::agents::colour(kind)
}

/// The worker whose step a card is: its name on the card, the card's edge in its colour.
#[derive(Clone, PartialEq)]
pub struct WhoCtx {
    pub name: String,
    pub colour: &'static str,
}

/// How deep a sub-agent card sits below the supervisor (a group's branch is 1).
#[derive(Clone, Copy, PartialEq)]
pub struct Depth(pub usize);

/// One sub-agent of the chat, as drawn.
#[derive(Clone, PartialEq)]
pub struct SubMeta {
    pub row_id: u64,
    pub name: String,
    pub colour: &'static str,
    pub task: String,
    pub running: bool,
    pub ok: bool,
    pub started_ms: f64,
    pub ended_ms: Option<f64>,
    pub child: Option<SessionLog>,
    pub folded: bool,
    pub fold_key: String,
    /// Its events carry times (the host stamped them), so its duration means something.
    pub timed: bool,
    /// Its newest run's id: what Open shows; its steps are `child`'s.
    pub latest: String,
    /// How many runs it has had (it picked up again); started in the background.
    pub runs: usize,
    pub background: bool,
}

/// Where a lane-graph row is drawn: a plain row of the thread, or item `k` of the group at `head`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GeoKey {
    Row(usize),
    Item(usize, usize),
}

/// The thread laid out: a slot per row, the sub-agents, where each turn's summary goes, and the
/// lane graph (turn 36: the same component as the Git widget's history).
#[derive(Clone, PartialEq, Default)]
pub struct Lay {
    pub slots: Vec<Slot>,
    pub subs: HashMap<String, SubMeta>,
    /// The row that ends each turn (drawn after it): the turn's (first, last) rows.
    pub summary_at: HashMap<usize, (usize, usize)>,
    pub geo: HashMap<GeoKey, (GraphRow, Dot)>,
    /// The widest row's lanes: every row's gutter is this wide, so the cards stay aligned.
    pub lanes: usize,
    /// Group items drawn as nothing (a sub-agent's copy of its task; its last words, shown as its result).
    pub skip: HashSet<(usize, usize)>,
}

/// A row with no node: every lane passes straight through (a count line).
pub fn as_gap(r: &GraphRow) -> GraphRow {
    let mut through: Vec<(usize, String)> = r.through.iter().chain(&r.into).chain(&r.out).cloned().collect();
    through.sort_by_key(|t| t.0);
    through.dedup_by_key(|t| t.0);
    GraphRow { lane: r.lane, colour: String::new(), through, into: vec![], out: vec![], width: r.width, gap: true }
}

/// Lay a log out. Subscribes to the row list, the sub-agent rows (their state), the children's row
/// lists and the folds; a streamed chunk into a row does not lay out again.
pub fn compute(log: SessionLog, prefs: Option<crate::prefs::PrefsCtx>) -> Lay {
    let rows = log.rows.read();
    let entry = log.entry.peek().clone();
    let folding = prefs.map(|p| p.folding(&entry.folder.path)).unwrap_or_default();
    let children = log.children.read();
    let folds_now = log.folds.read();
    let _ = &folds_now;
    let mut prows = Vec::with_capacity(rows.len());
    let mut subs = HashMap::new();
    let mut kids = HashMap::new();
    let mut folded = HashSet::new();
    for (i, r) in rows.iter().enumerate() {
        let id = log.id_at(i);
        let at = log.at_of(id);
        let (user, sub) = match &*r.peek() {
            Row::User { .. } => (true, None),
            Row::Subagent(_) => {
                let Row::Subagent(info) = &*r.read() else { unreachable!() };
                let sid = info.session_id.0.to_string();
                let running = info.state == "running";
                let colour = entry.subagent_colour(&sid).map(|c| c as usize).unwrap_or(subs.len() % 4);
                // One card per agent: its newest run's steps and result.
                let latest = info.latest().0.to_string();
                let child = children.get(&latest).copied();
                let listed = entry.subagents.iter().find(|c| c.is(&sid));
                let fold_key = log.fold_key(id, "sub");
                let open = log.is_open(&fold_key, crate::prefs::subagent_open(&folding, running));
                if !open {
                    folded.insert(sid.clone());
                }
                let crow: Vec<(u64, Option<f64>)> = child
                    .map(|c| {
                        let n = c.rows.read().len();
                        (0..n).map(|k| (c.id_at(k), c.at_of(c.id_at(k)))).collect()
                    })
                    .unwrap_or_default();
                kids.insert(sid.clone(), lanes::Child { running, end: info.ended_ms, rows: crow });
                subs.insert(
                    sid.clone(),
                    SubMeta {
                        row_id: id,
                        name: info.title.clone(),
                        colour: SUB_COLOURS[colour % 4],
                        task: info.task.clone(),
                        running,
                        ok: info.stop.as_deref().is_none_or(|s| s == "end_turn"),
                        started_ms: info.started_ms,
                        ended_ms: info.ended_ms,
                        child,
                        folded: !open,
                        fold_key,
                        timed: at.is_some(),
                        latest,
                        runs: info.runs.len().max(listed.map(|c| c.runs()).unwrap_or(1)),
                        background: info.background || listed.is_some_and(|c| c.background),
                    },
                );
                (false, Some(sid))
            }
            _ => (false, None),
        };
        prows.push(PRow { at, sub, user });
    }
    let slots = lanes::layout(&prows, &kids, &folded);
    let mut summary_at = HashMap::new();
    for (a, b) in lanes::turns(&prows) {
        let mut k = b;
        // A line the Editor marked after the turn's last step (accept-all turned off) sits after the turn's
        // summary, not inside the turn.
        while k > a && (slots[k] == Slot::Absorbed || matches!(&*rows[k].peek(), Row::Mark { .. } | Row::SystemWake { .. })) {
            k -= 1;
        }
        summary_at.insert(k, (a, b));
    }
    // The lane graph: the supervisor's steps on its line, each sub-agent's start, steps and result
    // on its own, forking from the supervisor's step before it and merging into the next.
    let main = agent_colour(entry.kind).to_owned();
    let mut nodes: Vec<(GeoKey, GraphNode)> = Vec::new();
    let mut main_next: HashMap<String, String> = HashMap::new();
    let mut forks: HashMap<String, Vec<String>> = HashMap::new();
    let mut next_of: HashMap<String, String> = HashMap::new();
    let mut last_main: Option<String> = None;
    let mut last_of: HashMap<String, String> = HashMap::new();
    let mut waiting: Vec<String> = Vec::new();
    let mut skip = HashSet::new();
    let add_main = |nodes: &mut Vec<(GeoKey, GraphNode)>, key: GeoKey, id: String, dot: Dot, last_main: &mut Option<String>, waiting: &mut Vec<String>, main_next: &mut HashMap<String, String>, next_of: &mut HashMap<String, String>| {
        if let Some(prev) = last_main.as_ref() {
            main_next.insert(prev.clone(), id.clone());
        }
        for w in waiting.drain(..) {
            next_of.insert(w, id.clone());
        }
        *last_main = Some(id.clone());
        nodes.push((key, GraphNode { id, colour: main.clone(), parents: vec![], dot }));
    };
    for (i, slot) in slots.iter().enumerate() {
        match slot {
            Slot::Absorbed => {}
            Slot::Plain => {
                let row = rows[i].peek();
                // A marked line is a divider across the chat, not a step: no dot on the agent's line.
                if is_delegation(log, &row) || matches!(&*row, Row::Mark { .. } | Row::SystemWake { .. }) {
                    continue;
                }
                if matches!(&*row, Row::User { .. }) {
                    // A turn starts: the line begins at the person's prompt, with no dot. A step of
                    // the turn before that sent sub-agents and had no step after them carries its
                    // line on to here, so the sub-agents never take the supervisor's lane.
                    if let Some(lm) = last_main.as_ref() {
                        if forks.contains_key(lm) && !main_next.contains_key(lm) {
                            main_next.insert(lm.clone(), format!("r{i}"));
                        }
                    }
                    last_main = None;
                    waiting.clear();
                    add_main(&mut nodes, GeoKey::Row(i), format!("r{i}"), Dot::None, &mut last_main, &mut waiting, &mut main_next, &mut next_of);
                } else {
                    add_main(&mut nodes, GeoKey::Row(i), format!("r{i}"), Dot::Filled, &mut last_main, &mut waiting, &mut main_next, &mut next_of);
                }
            }
            Slot::Head(items) => {
                for (k, p) in items.iter().enumerate() {
                    let key = GeoKey::Item(i, k);
                    match &p.item {
                        lanes::Item::Parent(j) => {
                            if is_delegation(log, &rows[*j].peek()) {
                                skip.insert((i, k));
                                continue;
                            }
                            add_main(&mut nodes, key, format!("r{j}"), Dot::Filled, &mut last_main, &mut waiting, &mut main_next, &mut next_of);
                        }
                        lanes::Item::Start(m) => {
                            let id = format!("s{m}");
                            let colour = subs.get(m).map(|s: &SubMeta| s.colour).unwrap_or(SUB_COLOURS[0]).to_owned();
                            if let Some(lm) = last_main.as_ref() {
                                forks.entry(lm.clone()).or_default().push(id.clone());
                            }
                            last_of.insert(m.clone(), id.clone());
                            let dot = if folded.contains(m) { Dot::Hollow } else { Dot::Filled };
                            nodes.push((key, GraphNode { id, colour, parents: vec![], dot }));
                        }
                        lanes::Item::Step(m, rid) => {
                            let s = subs.get(m);
                            // The task (the child's first message) and its last words (its result) are not drawn as steps.
                            let hidden = s.and_then(|s| s.child).is_some_and(|c| {
                                let pos = c.ids.peek().iter().position(|x| x == rid);
                                let is_task = pos.is_some_and(|k| matches!(&*c.rows.peek()[k].peek(), Row::User { .. }));
                                let last_text = !s.is_some_and(|s| s.running)
                                    && (0..c.rows.peek().len()).rev().find(|k| matches!(&*c.rows.peek()[*k].peek(), Row::Agent { .. })) == pos;
                                is_task || last_text
                            });
                            if hidden {
                                skip.insert((i, k));
                                continue;
                            }
                            let id = format!("t{m}:{rid}");
                            let colour = s.map(|s| s.colour).unwrap_or(SUB_COLOURS[0]).to_owned();
                            if let Some(prev) = last_of.insert(m.clone(), id.clone()) {
                                next_of.insert(prev, id.clone());
                            }
                            nodes.push((key, GraphNode { id, colour, parents: vec![], dot: Dot::Filled }));
                        }
                        lanes::Item::End(m) => {
                            let id = format!("e{m}");
                            let colour = subs.get(m).map(|s| s.colour).unwrap_or(SUB_COLOURS[0]).to_owned();
                            if let Some(prev) = last_of.insert(m.clone(), id.clone()) {
                                next_of.insert(prev, id.clone());
                            }
                            waiting.push(id.clone());
                            nodes.push((key, GraphNode { id, colour, parents: vec![], dot: Dot::Hollow }));
                        }
                    }
                }
            }
        }
    }
    // The supervisor's line still running (its last step sent sub-agents): it goes on to the end.
    if let Some(lm) = last_main.as_ref() {
        if forks.contains_key(lm) && !main_next.contains_key(lm) {
            main_next.insert(lm.clone(), "~end".into());
        }
    }
    for (_, n) in nodes.iter_mut() {
        let mut parents = Vec::new();
        if let Some(x) = main_next.get(&n.id).or_else(|| next_of.get(&n.id)) {
            parents.push(x.clone());
        }
        parents.extend(forks.get(&n.id).cloned().unwrap_or_default());
        n.parents = parents;
    }
    let graph: Vec<GraphNode> = nodes.iter().map(|(_, n)| n.clone()).collect();
    let rows_geo = crate::lanegraph::layout(&graph);
    let lanes_n = rows_geo.iter().map(|r| r.width).max().unwrap_or(1);
    let geo = nodes.iter().zip(rows_geo).map(|((k, n), r)| (*k, (r, n.dot))).collect();
    Lay { slots, subs, summary_at, geo, lanes: lanes_n, skip }
}

fn mmss(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn tally_row(t: &mut Tally, row: &Row) {
    if let Row::Tool(info) = row {
        if info.title == "delegate_task" {
            return;
        }
        match info.kind {
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => t.edits += 1,
            ToolKind::Read => t.reads += 1,
            ToolKind::Execute => t.runs += 1,
            ToolKind::Search | ToolKind::Fetch => t.searches += 1,
            _ => t.other += 1,
        }
    }
}

/// A sub-agent's tool calls and the words of what it did.
pub fn child_tally(child: Option<SessionLog>) -> Tally {
    let mut t = Tally::default();
    if let Some(c) = child {
        // Read (not peeked): a child's history can arrive after its branch is drawn.
        for r in c.rows.read().iter() {
            tally_row(&mut t, &r.read());
        }
    }
    t
}

/// The lane graph's gutter for a thread row (or a gap when it has no row of its own).
#[component]
pub fn ThreadGutter(lay: Lay, key_: GeoKey, #[props(default)] gap: bool) -> Element {
    match lay.geo.get(&key_) {
        Some((r, d)) => rsx! { LaneGutter { row: if gap { as_gap(r) } else { r.clone() }, lanes: lay.lanes, dot: if gap { Dot::Gap } else { *d } } },
        None => rsx! { LaneGutter { row: GraphRow::default(), lanes: lay.lanes, dot: Dot::Gap } },
    }
}

/// One step of a sub-agent, in its colour and with its name on it.
#[component]
fn StepRow(row: ReadSignal<Row>, row_id: u64, log: SessionLog, name: String, colour: &'static str, on_intent: EventHandler<ChatIntent>) -> Element {
    use_context_provider(|| WhoCtx { name: name.clone(), colour });
    use_context_provider(|| Depth(2));
    let is_text = matches!(&*row.read(), Row::Agent { .. } | Row::Thought { .. });
    rsx! {
        div { class: "step-row min-w-0 flex flex-col", "data-who": "{name}",
            style: "--who: {colour}",
            if is_text {
                div { class: "flex gap-2 items-baseline pl-2.5 border-l-[3px] rounded-sm", style: "border-color: {colour}",
                    span { class: "who-chip shrink-0 font-semibold text-[11.5px]", style: "color: {colour}", "{name}" }
                    div { class: "min-w-0 flex-1", MessageRow { row, row_id, log, on_intent } }
                }
            } else {
                MessageRow { row, row_id, log, on_intent }
            }
        }
    }
}

/// A run of steps the filter hides, as one line of counts.
#[component]
fn Hidden(counts: Vec<(String, &'static str, usize)>) -> Element {
    rsx! {
        div { class: "hidden-steps text-faint text-[11.5px] pt-0.5 pb-[9px] px-1",
            for (k, (name, colour, n)) in counts.iter().enumerate() {
                if k > 0 { " · " }
                span { style: "color: {colour}", "{name}" }
                " · {n} step"
                if *n != 1 { "s" }
            }
        }
    }
}

/// A group of sub-agents and everything that happened while they worked.
#[component]
pub fn BranchGroup(items: Vec<Placed>, head: usize, lay: Lay, log: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    let mut tick = use_signal(|| 0u32);
    let any_running = lay.subs.values().any(|s| s.running);
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(1000).await;
            if any_running {
                tick += 1;
            }
        }
    });
    let _ = tick();
    let entry = log.entry.read().clone();
    let main = agent_colour(entry.kind);
    let agent = entry.agent.0.rsplit('/').next().unwrap_or("agent").to_owned();
    let who = log.who.read().clone();
    let rows = log.rows.read().clone();
    // Each item's owner, for the filter.
    let owner = |it: &Item| -> Option<String> {
        match it {
            Item::Parent(_) => None,
            Item::Start(m) | Item::Step(m, _) | Item::End(m) => Some(m.clone()),
        }
    };
    let shows = |o: &Option<String>| match (&who, o) {
        (None, _) => true,
        (Some(Who::Supervisor), None) => true,
        (Some(Who::Sub(x)), Some(m)) => x == m,
        _ => false,
    };
    // The drawn list: visible items (with their index, for their lane-graph row), and runs of
    // hidden ones as counts (drawn on the first hidden item's row, as a gap).
    enum Drawn {
        Item(usize, Placed),
        Hidden(usize, Vec<(String, &'static str, usize)>),
    }
    let mut drawn: Vec<Drawn> = Vec::new();
    for (k, p) in items.into_iter().enumerate() {
        if lay.skip.contains(&(head, k)) {
            continue;
        }
        let o = owner(&p.item);
        if shows(&o) {
            drawn.push(Drawn::Item(k, p));
            continue;
        }
        if !matches!(p.item, Item::Step(..) | Item::Parent(_)) {
            continue;
        }
        let (name, colour) = match &o {
            None => (agent.clone(), main),
            Some(m) => (lay.subs.get(m).map(|s| s.name.clone()).unwrap_or_default(), lay.subs.get(m).map(|s| s.colour).unwrap_or(SUB_COLOURS[0])),
        };
        match drawn.last_mut() {
            Some(Drawn::Hidden(_, c)) => match c.iter_mut().find(|x| x.0 == name) {
                Some(x) => x.2 += 1,
                None => c.push((name, colour, 1)),
            },
            _ => drawn.push(Drawn::Hidden(k, vec![(name, colour, 1)])),
        }
    }
    rsx! {
        div { class: "branch-group flex flex-col",
            for d in drawn.into_iter() {
                match d {
                    Drawn::Hidden(k, counts) => rsx! {
                        div { key: "h{k}", class: "flex min-w-0",
                            ThreadGutter { lay: lay.clone(), key_: GeoKey::Item(head, k), gap: true }
                            div { class: "min-w-0 flex-1", Hidden { counts } }
                        }
                    },
                    Drawn::Item(k, p) => {
                        let g = GeoKey::Item(head, k);
                        match p.item.clone() {
                            Item::Parent(i) => {
                                let row = rows.get(i).copied();
                                rsx! {
                                    div { key: "p{i}", class: "flex min-w-0",
                                        ThreadGutter { lay: lay.clone(), key_: g }
                                        div { class: "min-w-0 flex-1 flex flex-col pb-[9px]",
                                            if let Some(r) = row { MessageRow { row: r, row_id: log.id_at(i), log, on_intent } }
                                        }
                                    }
                                }
                            }
                            Item::Start(m) => {
                                let s = lay.subs.get(&m).cloned();
                                rsx! {
                                    div { key: "s{m}", class: "flex min-w-0",
                                        ThreadGutter { lay: lay.clone(), key_: g }
                                        div { class: "min-w-0 flex-1 pb-[9px]",
                                            if let Some(s) = s { BranchHead { id: m.clone(), sub: s, log, on_intent } }
                                        }
                                    }
                                }
                            }
                            Item::Step(m, rid) => {
                                let s = lay.subs.get(&m).cloned();
                                let found = s.as_ref().and_then(|s| s.child).and_then(|c| {
                                    let k = c.ids.peek().iter().position(|x| *x == rid)?;
                                    Some((c, c.rows.peek()[k]))
                                });
                                rsx! {
                                    if let (Some(s), Some((c, r))) = (s, found) {
                                        div { key: "t{m}{rid}", class: "flex min-w-0",
                                            ThreadGutter { lay: lay.clone(), key_: g }
                                            div { class: "min-w-0 flex-1 pl-3 pb-[9px] @max-[480px]:pl-0",
                                                StepRow { row: r, row_id: rid, log: c, name: s.name.clone(), colour: s.colour, on_intent }
                                            }
                                        }
                                    }
                                }
                            }
                            Item::End(m) => {
                                let s = lay.subs.get(&m).cloned();
                                rsx! {
                                    div { key: "e{m}", class: "flex min-w-0",
                                        ThreadGutter { lay: lay.clone(), key_: g }
                                        div { class: "min-w-0 flex-1 pb-[9px]",
                                            if let Some(s) = s { BranchEnd { sub: s, on_intent } }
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

/// Where a sub-agent leaves the main line: open (↳ name, task, state, Open), or folded to one line.
#[component]
fn BranchHead(id: String, sub: SubMeta, log: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    let s = sub;
    let elapsed = if s.timed { mmss(s.ended_ms.unwrap_or_else(now_ms) - s.started_ms) } else { String::new() };
    let calls = child_tally(s.child).calls();
    let result = s.child.and_then(|c| c.last_text()).unwrap_or_default();
    let first_line = result.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
    let key = s.fold_key.clone();
    let folded = s.folded;
    let sid = agent_client_protocol_schema::v1::SessionId::new(s.latest.clone());
    let colour = s.colour;
    let runs = (s.runs > 1).then(|| format!("{} runs", s.runs));
    let calls_word = if calls == 1 { "1 tool call".to_owned() } else { format!("{calls} tool calls") };
    let calls_word = if elapsed.is_empty() { calls_word } else { format!("{calls_word} · {elapsed}") };
    // Commands it moved into the background and still running, whether or not it is done itself.
    let commands = log.entry.read().tasks.iter().filter(|t| t.running() && (t.owner == id || t.owner == s.latest || crate::wire::subagent_base(&t.owner) == id)).count();
    let commands_word = match commands {
        0 => None,
        1 => Some("1 command working".to_owned()),
        n => Some(format!("{n} commands working")),
    };
    rsx! {
        div { class: "branch-head flex items-center gap-2 min-h-[34px] px-2.5 rounded-[8px] border border-line bg-panel text-[12.5px] cursor-pointer select-none min-w-0",
            style: "border-left: 3px solid {colour}",
            "data-sub": "{id}", "data-state": if s.running { "running" } else { "done" }, "data-folded": if folded { "yes" } else { "no" },
            title: if folded { "Open this branch" } else { "Fold this branch" },
            onclick: move |_| log.set_open(&key, folded),
            if folded {
                span { class: "text-ghost shrink-0", "·" }
                span { class: "font-semibold shrink-0", style: "color: {colour}", "{s.name}" }
                span { class: "branch-found text-fg-dim truncate min-w-0", if first_line.is_empty() { "{s.task}" } else { "{first_line}" } }
                if s.background { BgTag {} }
                span { class: "ml-auto shrink-0 flex items-center gap-2 text-faint text-[11.5px] whitespace-nowrap",
                    if let Some(w) = commands_word.clone() {
                        span { class: "sub-commands flex items-center gap-1.5 text-blue", super::WorkRing { colour: "var(--color-purple)", size: 9 } "{w}" }
                    }
                    if s.running {
                        super::WorkRing { colour: "var(--color-blue)", size: 9 }
                    }
                    "{calls_word}"
                    if let Some(r) = runs.clone() { span { class: "runs", "{r}" } }
                }
            } else {
                span { class: "shrink-0", style: "color: {colour}", "↳" }
                span { class: "text-fg-strong font-semibold shrink-0", "{s.name}" }
                span { class: "text-faint shrink-0", "sub-agent" }
                span { class: "text-fg-dim truncate min-w-0", "{s.task}" }
                if s.background { BgTag {} }
                span { class: "ml-auto flex items-center gap-2 text-faint text-[11.5px] shrink-0",
                    if let Some(w) = commands_word.clone() {
                        span { class: "sub-commands flex items-center gap-1.5 text-blue", super::WorkRing { colour: "var(--color-purple)", size: 9 } "{w}" }
                    }
                    if s.running {
                        span { class: "flex items-center gap-1.5 text-blue", super::WorkRing { colour: "var(--color-blue)", size: 9 } "working" }
                        span { "{elapsed}" }
                    } else {
                        span { "{elapsed}" }
                    }
                    if let Some(r) = runs.clone() { span { class: "runs", "{r}" } }
                    if !s.running {
                        span { class: if s.ok { "text-green" } else { "text-red" }, if s.ok { "✓" } else { "ended" } }
                    }
                }
            }
            button { class: "open-sub shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer",
                title: "Its own record, read-only, in this pane (Ctrl-click: to the right)",
                onclick: move |e| { e.stop_propagation(); on_intent.call(ChatIntent::ShowSubagent { parent: log.entry.peek().session_id.clone(), child: sid.clone(), right: e.modifiers().ctrl() || e.modifiers().meta() }); },
                "Open ↗"
            }
        }
    }
}

/// "background": an agent Claude started in the background, which can work on after its reply.
#[component]
fn BgTag() -> Element {
    rsx! {
        span { class: "bg-tag shrink-0 h-[18px] inline-flex items-center px-1.5 rounded-[5px] border border-line2 text-fg-dim text-[10.5px]",
            title: "Started in the background: it can go on working after the reply",
            "background"
        }
    }
}

/// Where a sub-agent merges back: its name and its result.
#[component]
fn BranchEnd(sub: SubMeta, on_intent: EventHandler<ChatIntent>) -> Element {
    let s = sub;
    let result = s.child.and_then(|c| c.last_text()).unwrap_or_default();
    let elapsed = if s.timed { mmss(s.ended_ms.unwrap_or_else(now_ms) - s.started_ms) } else { String::new() };
    let sid = s.child.map(|c| c.entry.peek().session_id.0.to_string()).unwrap_or_default();
    let html = crate::markdown::to_html_linked(&result, &super::md_linker(sid.clone()));
    let upper = s.name.to_uppercase();
    rsx! {
        div { class: "branch-end flex gap-2.5 items-baseline px-2.5 py-1.5 rounded-[8px] bg-card text-[12.5px] min-w-0",
            style: "box-shadow: inset 3px 0 0 {s.colour}",
            span { class: "shrink-0 font-mono text-[11px] font-semibold tracking-wide", style: "color: {s.colour}", "{upper}" }
            div { class: "md text-fg min-w-0 flex-1", dangerous_inner_html: "{html}", onclick: move |e| super::md_click(&e, &sid, &on_intent) }
            span { class: "shrink-0 text-faint text-[11px]", "{elapsed}" }
        }
    }
}

/// The turn's division of labour in one line; each part filters the thread to that worker.
#[component]
pub fn TurnSummary(log: SessionLog, first: usize, last: usize, lay: Lay) -> Element {
    let entry = log.entry.read().clone();
    let agent = entry.agent.0.rsplit('/').next().unwrap_or("agent").to_owned();
    let rows = log.rows.read().clone();
    let mut mine = Tally::default();
    let mut subs: Vec<(String, SubMeta)> = Vec::new();
    // The calls it counts: (row id, tool call id), for its chip to open when there is no sub-agent to filter to.
    let mut counted: Vec<(u64, String)> = Vec::new();
    for (i, r) in rows.iter().enumerate().take(last + 1).skip(first) {
        let row = r.peek();
        let before = mine.calls();
        tally_row(&mut mine, &row);
        if mine.calls() > before {
            if let Row::Tool(t) = &*row {
                counted.push((log.id_at(i), t.id.clone()));
            }
        }
        if let Row::Subagent(info) = &*row {
            let id = info.session_id.0.to_string();
            if let Some(m) = lay.subs.get(&id) {
                subs.push((id, m.clone()));
            }
        }
    }
    if subs.is_empty() && mine.calls() == 0 {
        return rsx! {};
    }
    let who = log.who.read().clone();
    let mut w = log.who;
    // Its agent alone, no sub-agent: opens the calls it counts and brings the first into view.
    let opens = subs.is_empty() && !counted.is_empty();
    let sid = entry.session_id.0.to_string();
    let n_counted = counted.len();
    let chip_title = match (opens, n_counted) {
        (true, 1) => format!("Show the call {agent} made"),
        (true, n) => format!("Show the {n} calls {agent} made"),
        _ => format!("Show only {agent}'s steps"),
    };
    rsx! {
        div { class: "turn-summary flex flex-wrap items-center gap-1.5 pt-1 pb-2 text-[11.5px]",
            button { class: if who == Some(Who::Supervisor) { "summary-part inline-flex items-center gap-1.5 h-6 px-2 rounded-full border border-blue/60 bg-raised text-fg cursor-pointer" } else { "summary-part inline-flex items-center gap-1.5 h-6 px-2 rounded-full border border-line2 text-fg-dim cursor-pointer hover:text-fg" },
                "data-who": "supervisor", "data-opens": if opens { "{n_counted}" },
                title: "{chip_title}",
                onclick: move |_| {
                    if !opens {
                        w.set(if *w.peek() == Some(Who::Supervisor) { None } else { Some(Who::Supervisor) });
                        return;
                    }
                    for (row_id, _) in &counted {
                        log.set_open(&log.fold_key(*row_id, "card"), true);
                    }
                    if let Some((_, call)) = counted.first() {
                        show_call(&sid, call);
                    }
                },
                AgentIcon { kind: entry.kind, size: 12 }
                "{agent}: {mine.words()}"
            }
            for (id, m) in subs {
                {
                    let t = child_tally(m.child);
                    let on = who == Some(Who::Sub(id.clone()));
                    let id2 = id.clone();
                    rsx! {
                        button { key: "{id}", class: if on { "summary-part inline-flex items-center gap-1.5 h-6 px-2 rounded-full border border-blue/60 bg-raised text-fg cursor-pointer" } else { "summary-part inline-flex items-center gap-1.5 h-6 px-2 rounded-full border border-line2 text-fg-dim cursor-pointer hover:text-fg" },
                            "data-who": "{id}", title: "Show only {m.name}'s steps",
                            onclick: move |_| w.set(if *w.peek() == Some(Who::Sub(id2.clone())) { None } else { Some(Who::Sub(id2.clone())) }),
                            span { class: "size-2 rounded-full", style: "background: {m.colour}" }
                            "{m.name}: {t.words()}"
                        }
                    }
                }
            }
        }
    }
}

/// A chat's tool card brought into view, in the pane showing that chat (`other-call-chip-opens`), once it has drawn open.
fn show_call(session: &str, call: &str) {
    let sel = format!(
        ".tab-layer[data-tab-open=yes] .pane:has(.pane-header[data-session=\"{}\"]) .tool-card[data-tool-call=\"{}\"]",
        session.replace('"', "\\\""),
        call.replace('"', "\\\"")
    );
    spawn(async move {
        crate::clock::sleep_ms(50).await;
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
        if let Ok(Some(el)) = doc.query_selector(&sel) {
            let o = web_sys::ScrollIntoViewOptions::new();
            o.set_block(web_sys::ScrollLogicalPosition::Nearest);
            el.scroll_into_view_with_scroll_into_view_options(&o);
        }
    });
}

/// Who changed which file, from the edit cards of the chat and of its sub-agents: (the path the
/// card names, the sub-agent's name and colour, or `None` for the supervisor).
pub fn who_changed(log: SessionLog) -> Vec<(String, Option<(String, &'static str)>)> {
    let entry = log.entry.peek().clone();
    let mut out = Vec::new();
    let paths = |r: &Row| -> Vec<String> {
        match r {
            Row::Tool(t) if matches!(t.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) || !t.diffs.is_empty() => {
                let mut v: Vec<String> = t.diffs.iter().map(|d| d.path.clone()).collect();
                v.extend(t.locations.iter().map(|l| l.0.clone()));
                v
            }
            _ => vec![],
        }
    };
    for r in log.rows.peek().iter() {
        for p in paths(&r.peek()) {
            out.push((p, None));
        }
    }
    for (id, c) in log.children.peek().iter() {
        let colour = SUB_COLOURS[entry.subagent_colour(id).unwrap_or(0) as usize % 4];
        let name = entry.subagents.iter().find(|s| s.session_id.0.as_ref() == id).map(|s| s.title.clone()).unwrap_or_else(|| "sub-agent".into());
        for r in c.rows.peek().iter() {
            for p in paths(&r.peek()) {
                out.push((p, Some((name.clone(), colour))));
            }
        }
    }
    out
}

/// Whether a card's path names a review file (absolute, or relative to the folder).
pub fn same_file(card: &str, abs: &str, display: &str) -> bool {
    card == abs || card == display || abs.ends_with(&format!("/{}", card.trim_start_matches("./")))
}

/// A delegation's own tool card, drawn by its sub-agent's branch instead (nothing on its own).
pub fn is_delegation(log: SessionLog, row: &Row) -> bool {
    matches!(row, Row::Tool(t) if t.title == "delegate_task" && log.children.peek().keys().any(|k| k.ends_with(&t.id)))
}
