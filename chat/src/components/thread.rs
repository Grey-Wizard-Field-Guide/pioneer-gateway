//! The thread: a virtualised list over the session's log (the chat design's eight rules).
//!
//! 1. Only the rows in view plus ten above and ten below are in the DOM; the rest are two spacers.
//! 2. Heights are kept per row (a Fenwick tree, `fenwick.rs`): an estimate until the row is drawn,
//!    then its measured height; a correction above the view moves the scroll by the same amount.
//! 3. Tool output over 8 KB is collapsed and paged (`tool_card.rs`).
//! 4. A streamed chunk re-renders one row (each row is its own signal).
//! 5. At the end the view follows what arrives. Any scroll up by the reader leaves the end and the view
//!    stays where it is, whatever arrives; coming back within 64 px of the end follows again. Away from
//!  the end a quiet "to the latest" button sits over the thread above the box,
//!    marked new when something arrived below; Ctrl End does the same. An older page keeps the row
//!    being read where it is.
//! 6. Opening a session takes the newest page; older pages come one at a time near the top.
//! 7. Bodies over 4 KB more than 500 rows away are dropped and fetched back by span when near.
//! 8. Scroll, keystroke and append do O(log n + rows in view + rows crossed) work, never O(session).

use std::{cell::RefCell, rc::Rc};

use dioxus::prelude::*;

use super::{MessageRow, branches::{self, BranchGroup, GeoKey, ThreadGutter, TurnSummary}};
use crate::{
    fenwick::Heights,
    lanes::Slot,
    model::{ChatIntent, Row, SessionLog, TurnState, Who},
};

const MARGIN: usize = 10;
const FOLLOW_PX: f64 = 64.0;
/// How far from the end before the "to the latest" button shows with nothing new below: about
/// two short messages, so a nudge up to reread a line does not bring it.
const SHOW_PX: f64 = 200.0;
const KEEP_ROWS: usize = 500;

/// A row's height before it is drawn: by kind, so a long session places rows close to right.
fn estimate(row: &Row) -> f64 {
    match row {
        Row::User { text, atts, .. } => 46.0 + 20.0 * (text.len() / 70) as f64 + if atts.is_empty() { 0.0 } else { 84.0 },
        Row::Agent { text } => 24.0 + 21.0 * (text.len() / 95).min(200) as f64,
        Row::Thought { .. } => 22.0,
        Row::Tool(t) => if t.diffs.is_empty() && t.terminal.is_empty() { 36.0 } else { 160.0 },
        Row::Plan { entries } => 50.0 + 26.0 * entries.len() as f64,
        Row::Subagent(_) => 90.0,
        Row::Evicted { .. } => 120.0,
        _ => 24.0,
    }
}

#[derive(Default)]
struct Geometry {
    heights: Heights,
    prepended: usize,
    /// The window last drawn (a, b), for eviction by rows crossed.
    window: (usize, usize),
    /// Scroll to add after an older page went in front.
    pending_shift: f64,
    /// Subpixel fractional remainder from integer `set_scroll_top` rounding during scaled-viewport
    /// resize anchoring (used ONLY when `DisplayMountHost::is_any_viewport_scaled_global()` is true).
    scroll_frac: f64,
    /// Last integer `scrollTop` written by scaled-viewport resize anchoring, so manual user scrolls
    /// clear `scroll_frac`.
    scroll_written: Option<i32>,
    /// Rows whose bodies were asked for and have not come back (one request each).
    asked: std::collections::HashSet<u64>,
}

#[component]
pub fn Thread(log: SessionLog, #[props(default)] pane: String, on_intent: EventHandler<ChatIntent>) -> Element {
    let rows = log.rows.read();
    // A rewind being made: the thread shows what came before the message, nothing after.
    let pending = log.rewind.read().as_ref().map(|r| r.seq);
    let n = pending
        .and_then(|p| (0..rows.len()).find(|&i| log.span(log.id_at(i)).is_some_and(|(first, _)| first >= p)))
        .unwrap_or(rows.len());
    let geom = use_hook(|| Rc::new(RefCell::new(Geometry::default())));
    let el: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut view = use_signal(|| (0.0f64, 700.0f64));
    let mut follow = use_signal(|| true);
    let mut unseen = use_signal(|| 0usize);
    let mut last_n = use_hook(|| CopyValue::new(0usize));
    // Something arrived below while the reader was away from the end (a row's text grew, a
    // card changed, a row came), and whether the reader is far enough up for the button.
    let mut fresh = use_signal(|| false);
    // Where the view is: 0 at the very end, 1 near it, 2 far enough up for the button by itself.
    let mut place = use_signal(|| 0u8);
    // The last scroll event's (top, scroll height, client height): a move up by the reader is told
    // from one the page made (an end that shrank, a pane that grew, a correction above).
    let mut last_scroll = use_hook(|| CopyValue::new((0.0f64, 0.0f64, 0.0f64)));
    // A pointer is down on the thread (its scrollbar, a selection).
    let mut pressing = use_hook(|| CopyValue::new(false));
    // The newest row's id and whether its body was dropped, to tell its change from a fetch back.
    let mut last_row = use_hook(|| CopyValue::new((u64::MAX, false)));

    // Bring the heights up to the rows: older pages in front, new rows at the end.
    {
        let mut g = geom.borrow_mut();
        let pre = *log.prepended.peek();
        if pre > g.prepended {
            let k = pre - g.prepended;
            let front: Vec<f64> = rows.iter().take(k).map(|r| estimate(&r.peek())).collect();
            g.pending_shift += front.iter().sum::<f64>();
            g.heights.prepend(&front);
            g.prepended = pre;
            g.window = (g.window.0 + k, g.window.1 + k);
        }
        // Rows taken away (a pending row replaced): their heights go too, or the space below the
        // last row keeps them and the view stops at the end of nothing.
        if g.heights.len() > n {
            let keep: Vec<f64> = (0..n).map(|i| g.heights.get(i)).collect();
            g.heights = Default::default();
            for h in keep {
                g.heights.push(h);
            }
        }
        while g.heights.len() < n {
            let i = g.heights.len();
            let h = estimate(&rows[i].peek());
            g.heights.push(h);
        }
    }
    let (top, height) = view();
    let (a, b, pad_top, pad_bottom) = {
        let g = geom.borrow();
        let first = g.heights.index_at(top);
        let last = g.heights.index_at(top + height);
        let a = first.saturating_sub(MARGIN);
        let b = (last + MARGIN + 1).min(n);
        let pt = g.heights.prefix(a);
        let pb = g.heights.total() - g.heights.prefix(b);
        (a, b, pt, pb)
    };

    // After rows were added or put in front: follow the bottom, or keep the anchor, or count.
    {
        let geom = geom.clone();
        let el = el.clone();
        use_effect(move || {
            let n = log.rows.read().len();
            let before = *last_n.peek();
            last_n.set(n);
            let Some(e) = el.borrow().clone() else { return };
            let mut g = geom.borrow_mut();
            if g.pending_shift != 0.0 {
                e.set_scroll_top(e.scroll_top() + g.pending_shift as i32);
                g.pending_shift = 0.0;
            } else if *follow.peek() {
                e.set_scroll_top(e.scroll_height());
            } else if n > before && n > 0 && matches!(&*log.rows.peek()[n - 1].peek(), Row::User { .. }) && before > 0 {
                // The person's own message brings the view back to the end.
                follow.set(true);
                unseen.set(0);
                fresh.set(false);
                e.set_scroll_top(e.scroll_height());
            } else if n > before {
                unseen += n - before;
            }
        });
    }
    // Auto-scroll when a new in-flight mid-turn steer appears so the user always sees their message immediately.
    {
        let el = el.clone();
        let mut last_inflight = use_hook(|| CopyValue::new(0usize));
        use_effect(move || {
            let count = log.inflight_steers.read().len();
            let prev = *last_inflight.peek();
            last_inflight.set(count);
            if count > prev {
                if let Some(e) = el.borrow().clone() {
                    follow.set(true);
                    unseen.set(0);
                    fresh.set(false);
                    e.set_scroll_top(e.scroll_height());
                }
            }
        });
    }
    // The newest row changing (a reply streaming in, a card's state) while away from the end
    // marks the button new. Subscribes to the newest row only; older pages put in front do not count.
    {
        let el = el.clone();
        use_effect(move || {
            let rows = log.rows.read();
            let Some(last) = rows.last() else { return };
            // What came below moves the end away from a view that stays (no scroll event says so).
            if !*follow.peek() {
                if let Some(x) = el.borrow().as_ref() {
                    let p = place_of(x.scroll_height() as f64 - (x.scroll_top() as f64 + x.client_height() as f64));
                    if *place.peek() != p {
                        place.set(p);
                    }
                }
            }
            let evicted = matches!(&*last.read(), Row::Evicted { .. });
            let id = log.id_at(rows.len() - 1);
            let (was_id, was_evicted) = *last_row.peek();
            last_row.set((id, evicted));
            if was_id == u64::MAX || evicted || (id == was_id && was_evicted) {
                return;
            }
            if !*follow.peek() && !*fresh.peek() {
                fresh.set(true);
            }
        });
    }

    let session_id = log.entry.peek().session_id.clone();
    let on_scroll = {
        let geom = geom.clone();
        let el = el.clone();
        let sid = session_id.clone();
        move |e: ScrollEvent| {
            let top = e.scroll_top();
            let h = e.client_height() as f64;
            let sh = e.scroll_height() as f64;
            let gap = sh - (top + h);
            let at_bottom = gap < FOLLOW_PX;
            // The reader moved up: the top went up in a pure scroll (the content and the thread kept their
            // heights), or while a pointer is down on the thread (its scrollbar dragged, a selection
            // pulled up). A wheel turned up is taken at once, in `onwheel`. The page's own moves are
            // not: a shrunk end or a taller pane clamps the top, a correction above shrinks the content.
            let (lt, lsh, lh) = *last_scroll.peek();
            last_scroll.set((top, sh, h));
            let pure = (sh - lsh).abs() < 0.5 && (h - lh).abs() < 0.5;
            let moved_up = top < lt - 0.5 && (pure || *pressing.peek());
            // Back to following only when the reader comes down to within the follow distance of the
            // end (the top went down and the gap shrank; a correction above moves the top and the
            // content alike and leaves the gap, and a clamp at a shrunk end moves the top up).
            let came_down = at_bottom && top > lt + 0.5 && gap < (lsh - lt - lh) - 0.5;
            if moved_up {
                if *follow.peek() {
                    follow.set(false);
                }
            } else if came_down {
                if !*follow.peek() {
                    follow.set(true);
                }
                if *unseen.peek() != 0 {
                    unseen.set(0);
                }
                if *fresh.peek() {
                    fresh.set(false);
                }
            }
            // Following but left short of the end by what grew between the page's move and this
            // event: back to the end (never after a move up by the reader).
            if *follow.peek() && gap > 0.5 {
                if let Some(x) = el.borrow().as_ref() {
                    x.set_scroll_top(x.scroll_height());
                }
            }
            let p = place_of(gap);
            if *place.peek() != p {
                place.set(p);
            }
            view.set((top, h));
            // An older page when the reader is within one page-height of the top.
            if top < h && *log.has_more.peek() && !*log.loading_older.peek() {
                on_intent.call(ChatIntent::LoadOlder { session_id: sid.clone() });
            }
            // Rule 7, by the rows the window crossed: drop far bodies, fetch back near ones.
            let mut g = geom.borrow_mut();
            if crate::features::display_host::DisplayMountHost::is_any_viewport_scaled_global()
                && g.scroll_written.is_none_or(|w| (top - w as f64).abs() > 1.5)
            {
                g.scroll_frac = 0.0;
                g.scroll_written = None;
            }
            let first = g.heights.index_at(top);
            let last = g.heights.index_at(top + h);
            let (na, nb) = (first.saturating_sub(MARGIN), (last + MARGIN + 1).min(g.heights.len()));
            let (oa, ob) = g.window;
            g.window = (na, nb);
            drop(g);
            let total = log.rows.peek().len();
            // The kept zones, old and new: the window and 500 rows either side.
            let (lo_old, hi_old) = (oa.saturating_sub(KEEP_ROWS).min(total), (ob + KEEP_ROWS).min(total));
            let (lo_new, hi_new) = (na.saturating_sub(KEEP_ROWS).min(total), (nb + KEEP_ROWS).min(total));
            // Rows that left the kept zone (old minus new).
            for i in (lo_old..hi_old.min(lo_new)).chain(lo_old.max(hi_new)..hi_old) {
                if log.evict(i) {
                    geom.borrow_mut().asked.remove(&log.id_at(i));
                }
            }
            // Rows that came into it (new minus old), and any evicted row in view.
            let near = (lo_new..hi_new.min(lo_old)).chain(lo_new.max(hi_old)..hi_new).chain(na..nb);
            for i in near {
                if log.is_evicted(i) {
                    let id = log.id_at(i);
                    if !geom.borrow_mut().asked.insert(id) {
                        continue;
                    }
                    if let Some((from, to)) = log.span(id) {
                        on_intent.call(ChatIntent::Rehydrate { session_id: sid.clone(), row_id: id, from, to });
                    }
                }
            }
        }
    };

    // Report whether this pane is currently scrolled away from the bottom (where pending `.gate`
    // cards live) so the Global Approval Tray surfaces scrolled-up approvals on the active pane.
    let scrolled_ctx = try_use_context::<super::approval_tray::ScrolledUpPanesCtx>();
    {
        let pane_id = pane.clone();
        use_effect(move || {
            let away = !follow() && place() != 0;
            if let Some(mut ctx) = scrolled_ctx {
                if pane_id.is_empty() {
                    return;
                }
                let present = ctx.0.peek().contains(&pane_id);
                if away && !present {
                    ctx.0.write().insert(pane_id.clone());
                } else if !away && present {
                    ctx.0.write().remove(&pane_id);
                }
            }
        });
    }
    {
        let pane_id = pane.clone();
        use_drop(move || {
            if let Some(mut ctx) = scrolled_ctx {
                if !pane_id.is_empty() && ctx.0.peek().contains(&pane_id) {
                    ctx.0.write().remove(&pane_id);
                }
            }
        });
    }

    let has_more = *log.has_more.read();
    let loading = *log.loading_older.read();
    let jump = unseen();
    let is_new = jump > 0 || fresh();
    // Hidden at the very end, even when not following (the end came up to a view that stayed).
    let show_latest = !follow() && place() != 0 && (place() == 2 || is_new);
    // Who did what: the rows laid out as the branch graph (only when the row list, a sub-agent's
    // state, a child's rows or a fold change).
    // The folding in this chat's folder is read inside, so a change lays it out again.
    let prefs = try_use_context::<crate::prefs::PrefsCtx>();
    let lay = use_memo(move || branches::compute(log, prefs));
    let lay_now = lay.read().clone();
    let kind = log.entry.peek().kind;
    let running_turn = matches!(*log.turn.read(), TurnState::Running | TurnState::Stopping);
    let last_turn_start = rows.iter().rposition(|r| matches!(&*r.peek(), Row::User { .. })).unwrap_or(0);
    // The filter: with one sub-agent chosen, the supervisor's own rows outside groups shrink to a
    // count per run (the first row of the run shows it; the rest draw nothing).
    let who = log.who.read().clone();
    let mut hidden_runs: std::collections::HashMap<usize, usize> = Default::default();
    let mut hidden: std::collections::HashSet<usize> = Default::default();
    if matches!(who, Some(Who::Sub(_))) {
        let mut run_start: Option<usize> = None;
        for (i, r) in rows.iter().enumerate() {
            let plain_step = lay_now.slots.get(i) == Some(&Slot::Plain) && !matches!(&*r.peek(), Row::User { .. }) && !branches::is_delegation(log, &r.peek());
            if plain_step {
                hidden.insert(i);
                let st = *run_start.get_or_insert(i);
                *hidden_runs.entry(st).or_insert(0) += 1;
            } else if lay_now.slots.get(i) != Some(&Slot::Absorbed) {
                run_start = None;
            }
        }
    }
    // Rows drawn by their group's head take no height.
    {
        let mut g = geom.borrow_mut();
        for i in a..b {
            let delegation = rows.get(i).is_some_and(|r| branches::is_delegation(log, &r.peek()));
            if lay_now.slots.get(i) == Some(&Slot::Absorbed) || delegation || (hidden.contains(&i) && !hidden_runs.contains_key(&i)) {
                if g.heights.get(i) != 0.0 {
                    g.heights.set(i, 0.0);
                }
            }
        }
    }
    // A fork: "Forked from <name> · <date>" where the copied history ends, before the first
    // row of its own (a row numbered from the fork's first event on, or not numbered yet), else after
    // the last row.
    let fork = log.entry.read().parent.clone();
    let fork_at = fork.as_ref().map(|f| f.seq);
    let own = |i: usize| -> bool { fork_at.is_some_and(|at| log.span(log.id_at(i)).is_none_or(|(first, _)| first >= at)) };
    let fork_before = |i: usize| -> bool { fork_at.is_some() && own(i) && if i == 0 { !has_more } else { !own(i - 1) } };
    let fork_last = fork_at.is_some() && (n == 0 || !own(n - 1)) && !(n == 0 && has_more);
    let fork_line = fork.as_ref().map(|f| {
        let when = crate::clock::parse_rfc3339(&f.at).map(crate::clock::day_month).unwrap_or_default();
        (f.name.clone(), when)
    });
    // A rewound chat: "Rewound here" where each earlier branch on its line left it, before the
    // first row from there on (or after the last row, before anything was said since).
    let rewound: Vec<(u64, String, String)> = log
        .entry
        .read()
        .branches_on_line()
        .into_iter()
        .map(|b| (b.seq, crate::clock::parse_rfc3339(&b.at).map(crate::clock::day_month).unwrap_or_default(), b.record.clone()))
        .collect();
    let after = |i: usize, at: u64| -> bool { log.span(log.id_at(i)).is_none_or(|(first, _)| first >= at) };
    let rewound_before = |i: usize| -> Vec<(String, String)> {
        rewound.iter().filter(|(at, _, _)| after(i, *at) && if i == 0 { !has_more } else { !after(i - 1, *at) }).map(|(_, w, r)| (w.clone(), r.clone())).collect()
    };
    let rewound_last: Vec<(String, String)> = rewound
        .iter()
        .filter(|(at, _, _)| pending.is_none() && (n == 0 || !after(n - 1, *at)) && !(n == 0 && has_more))
        .map(|(_, w, r)| (w.clone(), r.clone()))
        .collect();
    let agent_name = log.entry.peek().agent.0.rsplit('/').next().unwrap_or("agent").to_owned();
    let main_colour = branches::agent_colour(kind);
    rsx! {
        div { class: "relative flex-1 min-h-0 flex flex-col",
            div { class: "thread flex-1 min-h-0 overflow-y-auto [overflow-anchor:none]", "data-rows": "{n}", "data-window": "{a}-{b}",
                onmounted: {
                    let el = el.clone();
                    move |e: MountedEvent| {
                        if let Some(x) = e.data().downcast::<web_sys::Element>() {
                            *el.borrow_mut() = Some(x.clone());
                            x.set_scroll_top(x.scroll_height());
                        }
                        let _ = &e;
                    }
                },
                onscroll: on_scroll,
                onpointerdown: move |_| pressing.set(true),
                onpointerup: move |_| pressing.set(false),
                onpointercancel: move |_| pressing.set(false),
                // Keys that scroll the thread up leave the end at once, as the wheel does.
                onkeydown: {
                    let el = el.clone();
                    move |e: KeyboardEvent| {
                        let up = matches!(e.key(), Key::PageUp | Key::ArrowUp | Key::Home) || (e.key() == Key::Character(" ".into()) && e.modifiers().shift());
                        if up && *follow.peek() && el.borrow().as_ref().is_some_and(|x| x.scroll_top() > 0) {
                            follow.set(false);
                        }
                    }
                },
                // A wheel turned up leaves the end at once: its scroll event can come after
                // the page has already moved the view to new content at the end, and read as no move.
                onwheel: {
                    let el = el.clone();
                    move |e: WheelEvent| {
                        let dy = match e.delta() {
                            dioxus::html::geometry::WheelDelta::Pixels(v) => v.y,
                            dioxus::html::geometry::WheelDelta::Lines(v) => v.y,
                            dioxus::html::geometry::WheelDelta::Pages(v) => v.y,
                        };
                        let can_go_up = el.borrow().as_ref().is_some_and(|x| x.scroll_top() > 0);
                        if dy < 0.0 && can_go_up && *follow.peek() {
                            follow.set(false);
                        }
                    }
                },
                // The composer below grew or shrank: at the end, stay at the end; elsewhere the
                // top row stays where it is.
                onresize: {
                    let el = el.clone();
                    move |_: ResizeEvent| {
                        if *follow.peek() {
                            if let Some(x) = el.borrow().as_ref() {
                                x.set_scroll_top(x.scroll_height());
                            }
                        }
                    }
                },
                div { class: "thread-body w-full py-4 px-3 @[640px]:px-5",
                    if has_more || loading {
                        div { class: "text-center text-faint text-[11.5px] pb-2", if loading { "loading earlier messages…" } else { "earlier messages above" } }
                    }
                    div { style: "height: {pad_top}px" }
                    for i in a..b {
                        {
                            let id = log.id_at(i);
                            let row = rows[i];
                            let geom = geom.clone();
                            let el = el.clone();
                            let slot = lay_now.slots.get(i).cloned().unwrap_or(Slot::Plain);
                            let is_user = matches!(&*row.peek(), Row::User { .. });
                            let delegation = branches::is_delegation(log, &row.peek());
                            let summary = lay_now.summary_at.get(&i).copied().filter(|(f, _)| !(running_turn && *f >= last_turn_start));
                            let _drawn = !matches!(slot, Slot::Absorbed) && !(hidden.contains(&i) && !hidden_runs.contains_key(&i));
                            let lay_row = lay_now.clone();
                            let forked_here = fork_before(i);
                            let fl = fork_line.clone();
                            let rewound_here = rewound_before(i);
                            rsx! {
                                div { key: "{id}", class: "flex flex-col", "data-row": "{i}",
                                    onresize: move |e: ResizeEvent| {
                                        let Ok(size) = e.get_border_box_size() else { return };
                                        let h = size.height;
                                        // A row leaving the DOM reports 0; it keeps its last height.
                                        if h < 1.0 {
                                            return;
                                        }
                                        let mut g = geom.borrow_mut();
                                        let old = g.heights.get(i);
                                        if (h - old).abs() < 0.5 {
                                            return;
                                        }
                                        if crate::features::display_host::DisplayMountHost::is_any_viewport_scaled_global() {
                                            use feature_slots::scroll_anchor::{
                                                EARLIER_BANNER_PX, THREAD_TOP_PAD,
                                                apply_scroll_delta, resize_scroll_delta,
                                            };
                                            let top_pad = THREAD_TOP_PAD
                                                + if *log.has_more.peek() || *log.loading_older.peek() {
                                                    EARLIER_BANNER_PX
                                                } else {
                                                    0.0
                                                };
                                            let row_top_before = top_pad + g.heights.prefix(i);
                                            g.heights.set(i, h);
                                            if let Some(x) = el.borrow().as_ref() {
                                                if *follow.peek() {
                                                    g.scroll_frac = 0.0;
                                                    g.scroll_written = None;
                                                    drop(g);
                                                    x.set_scroll_top(x.scroll_height());
                                                } else {
                                                    let cur = x.scroll_top();
                                                    let d = resize_scroll_delta(cur as f64, row_top_before, old, h);
                                                    if d.abs() >= 0.5 {
                                                        let (target, next_frac) = apply_scroll_delta(cur, g.scroll_frac, d);
                                                        g.scroll_frac = next_frac;
                                                        g.scroll_written = Some(target);
                                                        drop(g);
                                                        x.set_scroll_top(target);
                                                    } else {
                                                        drop(g);
                                                    }
                                                }
                                            } else {
                                                drop(g);
                                            }
                                            return;
                                        }
                                        g.heights.set(i, h);
                                        drop(g);
                                        // A row above the view changed height: move the scroll with it.
                                        if let Some(x) = el.borrow().as_ref() {
                                            if *follow.peek() {
                                                x.set_scroll_top(x.scroll_height());
                                            } else {
                                                let first = geom.borrow().heights.index_at(x.scroll_top() as f64);
                                                if i < first {
                                                    x.set_scroll_top(x.scroll_top() + (h - old) as i32);
                                                }
                                            }
                                        }
                                    },
                                    if forked_here {
                                        if let Some((name, when)) = fl {
                                            ForkedFrom { name, when }
                                        }
                                    }
                                    for (when, record) in rewound_here {
                                        RewoundHere { key: "{record}", when, record: record.clone(), on_intent }
                                    }
                                    match slot {
                                        Slot::Absorbed => rsx! {},
                                        Slot::Head(items) => rsx! { BranchGroup { items, head: i, lay: lay_row.clone(), log, on_intent } },
                                        Slot::Plain if hidden_runs.contains_key(&i) => {
                                            let n = hidden_runs[&i];
                                            rsx! {
                                                div { class: "flex min-w-0",
                                                    ThreadGutter { lay: lay_row.clone(), key_: GeoKey::Row(i), gap: true }
                                                    div { class: "hidden-steps text-faint text-[11.5px] pt-0.5 pb-[9px] px-1",
                                                        span { style: "color: {main_colour}", "{agent_name}" }
                                                        " · {n} step"
                                                        if n != 1 { "s" }
                                                    }
                                                }
                                            }
                                        }
                                        Slot::Plain if hidden.contains(&i) || delegation => rsx! {},
                                        Slot::Plain if is_user => rsx! {
                                            div { class: "flex min-w-0",
                                                ThreadGutter { lay: lay_row.clone(), key_: GeoKey::Row(i) }
                                                div { class: "row-gap min-w-0 flex-1 flex flex-col pb-[9px]", MessageRow { row, row_id: id, log, on_intent } }
                                            }
                                        },
                                        Slot::Plain => rsx! {
                                            div { class: "flex min-w-0",
                                                ThreadGutter { lay: lay_row.clone(), key_: GeoKey::Row(i) }
                                                div { class: "row-gap min-w-0 flex-1 flex flex-col pb-[9px]", MessageRow { row, row_id: id, log, on_intent } }
                                            }
                                        },
                                    }
                                    if let Some((first, last)) = summary {
                                        TurnSummary { log, first, last, lay: lay_row.clone() }
                                    }
                                }
                            }
                        }
                    }
                    div { style: "height: {pad_bottom}px" }
                    {
                        let inflight = log.inflight_steers.read().clone();
                        rsx! {
                            for steer in inflight {
                                InflightSteerRow { key: "{steer.steer_id}", steer }
                            }
                        }
                    }
                    if fork_last {
                        if let Some((name, when)) = fork_line.clone() {
                            ForkedFrom { name, when }
                        }
                    }
                    for (when, record) in rewound_last {
                        RewoundHere { key: "{record}", when, record: record.clone(), on_intent }
                    }
                }
            }
            // Back to the bottom: quiet (the raised panel's colour, an arrow) until something new
            // is below, then the accent's dot and how many messages came.
            if show_latest {
                button {
                    class: if is_new { "to-latest absolute bottom-3 left-1/2 -translate-x-1/2 z-10 flex items-center gap-1.5 h-8 pl-2.5 pr-3 rounded-full border border-blue-edge/60 bg-raised text-fg shadow-[0_6px_20px_rgba(0,0,0,0.5)] cursor-pointer hover:text-fg-strong hover:border-blue-edge transition-colors" } else { "to-latest absolute bottom-3 left-1/2 -translate-x-1/2 z-10 flex items-center justify-center h-8 w-8 rounded-full border border-line2 bg-raised text-fg-dim shadow-[0_6px_20px_rgba(0,0,0,0.5)] cursor-pointer hover:text-fg-strong hover:border-blue-edge transition-colors" },
                    "data-new": if is_new { "yes" } else { "no" },
                    title: if is_new { "New below · back to the latest (Ctrl End)" } else { "Back to the latest (Ctrl End)" },
                    "aria-label": "Back to the latest",
                    onclick: {
                        let el = el.clone();
                        move |_| {
                            follow.set(true);
                            unseen.set(0);
                            fresh.set(false);
                            if let Some(x) = el.borrow().as_ref() {
                                x.set_scroll_top(x.scroll_height());
                            }
                        }
                    },
                    svg { class: "shrink-0", width: "15", height: "15", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.6", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                        path { d: "M8 3v9.5" }
                        path { d: "M4 8.5 8 12.5l4-4" }
                    }
                    if is_new {
                        span { class: "to-latest-dot h-1.5 w-1.5 rounded-full bg-blue shrink-0" }
                        span { class: "text-[12px] font-semibold text-blue whitespace-nowrap",
                            if jump > 0 { "{jump} new" } else { "New below" }
                        }
                    }
                }
            }
        }
    }
}

/// Where the view is against the end, by the space below it: 0 at the very end, 1 near, 2 far enough up
/// for the "to the latest" button with nothing new below.
fn place_of(gap: f64) -> u8 {
    if gap < 1.0 {
        0
    } else if gap <= SHOW_PX {
        1
    } else {
        2
    }
}

/// Where a chat was rewound: "Rewound here · <date>", and its earlier branch to read.
#[component]
fn RewoundHere(when: String, record: String, on_intent: EventHandler<ChatIntent>) -> Element {
    rsx! {
        div { class: "rewound-here flex items-center gap-2 text-muted text-[11.5px] whitespace-nowrap mt-1 mb-3", "data-record": "{record}",
            span { class: "flex-1 h-px bg-line" }
            svg { class: "shrink-0 text-blue", width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                path { d: "M3.5 6.5h6.25a3.25 3.25 0 0 1 0 6.5H7" }
                path { d: "M6 4 3.5 6.5 6 9" }
            }
            span { class: "rewound-text truncate min-w-0", "Rewound here · {when}" }
            span { class: "text-ghost", "·" }
            button { class: "rewound-read text-blue hover:underline cursor-pointer",
                title: "What came after this point before the rewind, kept as it was: read only",
                onclick: move |_| on_intent.call(ChatIntent::OpenBranch { record: record.clone() }),
                "Read the earlier branch"
            }
            span { class: "flex-1 h-px bg-line" }
        }
    }
}

/// One mid-turn steer currently in flight to the agent adapter, rendered directly in the thread
/// immediately so user words never vanish while waiting for the agent's next step.
#[component]
fn InflightSteerRow(steer: crate::wire::InflightSteer) -> Element {
    if let Some(from) = steer.mail_from {
        return rsx! {
            div { class: "flex min-w-0",
                div { class: "row-gap min-w-0 flex-1 flex flex-col pb-[9px]",
                    div {
                        class: "inflight-mail-steer flex items-center gap-2 px-3 py-2 rounded-[10px] border border-dashed border-cyan/50 bg-cyan/5 text-[12px] text-cyan",
                        "data-steer-state": "sending",
                        "data-steer-id": "{steer.steer_id}",
                        span { class: "size-[6px] rounded-full bg-yellow animate-pulse shrink-0" }
                        span { class: "font-semibold shrink-0", "Mail from {from}" }
                        span { class: "text-yellow text-[11px] font-semibold shrink-0", "· Sending at next step…" }
                    }
                }
            }
        };
    }
    let atts: Vec<crate::model::Att> = steer
        .blocks
        .iter()
        .filter_map(|b| crate::model::att_of(b, &steer.text))
        .collect();
    rsx! {
        div { class: "flex min-w-0",
            div { class: "row-gap min-w-0 flex-1 flex flex-col pb-[9px]",
                div { class: "user-row group flex justify-end min-w-0",
                    div { class: "relative flex min-w-0 max-w-[min(720px,80%)]",
                        div {
                            class: "user-bubble inflight-steer min-w-0 bg-raised border border-blue-edge/60 rounded-[12px_12px_4px_12px] px-[13px] py-[9px] text-fg-strong whitespace-pre-wrap",
                            "data-mid-turn": "yes",
                            "data-steer-state": "sending",
                            "data-steer-id": "{steer.steer_id}",
                            div {
                                class: "mid-turn-tag flex items-center gap-1.5 pb-1 text-yellow text-[11px] font-semibold",
                                title: "Sent to the agent — it will pick this up at its next step. Click Stop & send now to interrupt immediately.",
                                span { class: "size-[6px] rounded-full bg-yellow animate-pulse" }
                                "Sending at next step…"
                            }
                            if !steer.text.is_empty() {
                                "{steer.text}"
                            }
                            if !atts.is_empty() {
                                super::attachments::SentAtts { atts }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A fork's quiet line where the copied history ends: "Forked from <name> · <date>".
#[component]
fn ForkedFrom(name: String, when: String) -> Element {
    rsx! {
        div { class: "forked-from flex items-center gap-2 text-muted text-[11.5px] whitespace-nowrap mt-1 mb-3",
            span { class: "flex-1 h-px bg-line" }
            svg { class: "shrink-0 text-blue", width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round", "aria-hidden": "true",
                circle { cx: "4.5", cy: "3.5", r: "1.5" }
                circle { cx: "11.5", cy: "3.5", r: "1.5" }
                circle { cx: "8", cy: "12.5", r: "1.5" }
                path { d: "M4.5 5v1.2c0 1.6 1.2 2.4 3.5 2.4s3.5-.8 3.5-2.4V5M8 8.6V11" }
            }
            span { class: "forked-from-text truncate min-w-0", "Forked from {name} · {when}" }
            span { class: "flex-1 h-px bg-line" }
        }
    }
}
