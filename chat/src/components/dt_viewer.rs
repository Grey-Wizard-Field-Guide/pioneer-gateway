//! The Session viewer (group 1): how the memory has compressed a session (the
//! pyramid), what a read of it pulls (red bars under the blocks it takes, and the read as the calculator's
//! cache view, bar height by rank) and the read's own text, with Copy, for the whole session or a part
//! dragged across the pyramid.
//!
//! It draws what it is given. Every block, span and text is the Memory Service's answer, asked through the
//! Gateway Service (`host/memory`); the pane has no cover planner, no fill and no token counter (the owner's
//! boundary). Unlocked it shows the chat you are in, in its tab; locked, it keeps its session (its
//! id in the memory, as the pane's `open`). It reads again when it opens, moves to another chat, is
//! focused, or the memory says that session changed (`host/memory_changed`); never on a timer.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use dioxus::prelude::*;
use serde_json::Value;
use wire::{MemoryRequest, PaneWidget, Shape};

use super::{
    PaneCtx,
    registry::WidgetProps,
    workspace_view::{pane_tab, pane_tab_mut},
};
use crate::workspace as wsp;

/// How the page asks the host (provided in `main`).
#[derive(Clone)]
pub struct MemoryCall(pub Rc<dyn Fn(MemoryRequest) -> futures::channel::oneshot::Receiver<Result<Value, String>>>);

async fn ask(call: &MemoryCall, r: MemoryRequest) -> Result<Value, String> {
    let rx = (call.0)(r);
    rx.await.map_err(|_| "no answer from the host".to_string())?
}

/// The memory's changes, per session: a count each pane showing that session follows.
static CHANGES: GlobalSignal<HashMap<String, u32>> = Signal::global(HashMap::new);
/// What each viewer pane shows, for its header.
static HEADS: GlobalSignal<HashMap<String, Head>> = Signal::global(HashMap::new);

/// The memory says this session's blocks may have changed.
pub fn changed(session: String) {
    *CHANGES.write().entry(session).or_default() += 1;
}

#[derive(Clone, PartialEq, Default)]
struct Head {
    title: String,
    source: String,
    beats: Option<u64>,
    /// The kind of the Editor chat shown, when it is one (`agents-declare-route-and-label`: its agent is the chat's own).
    kind: Option<wire::AgentKind>,
}

#[derive(Clone, PartialEq, Debug)]
struct Tile {
    id: String,
    lo: u64,
    hi: u64,
}

#[derive(Clone, PartialEq, Debug)]
struct Block {
    id: String,
    rank: u64,
    index: u64,
    lo: u64,
    hi: u64,
    text: Option<String>,
}

#[derive(Clone, PartialEq, Debug, Default)]
struct Read {
    blocks: Vec<Block>,
    text: String,
    window: (u64, u64),
    /// The express answer's `warnings`, as the memory gives them (rule 5 of Rank target,: a read cut to size
    /// says so); shown only behind `viewer-read-warnings`.
    warnings: Vec<String>,
}

/// Where a fork came from ("forked sessions should have at least a link back to the session
/// they were forked from"): the the memory service's own record (`origin`, `branch_point`) when it has one, else the
/// Gateway's (the chat's fork parent), so a fork whose agent keeps the parent's history by reference
/// (Codex's newer forks) still says where its history is.
#[derive(Clone, PartialEq, Debug, Default)]
struct Fork {
    /// The parent's id in the memory, when known.
    memory: Option<String>,
    /// The parent chat in the Editor, when known.
    chat: Option<String>,
    name: String,
    /// The parent's beat where the fork's own history starts.
    at_beat: Option<u64>,
    /// The fork point in the parent's beats, as the memory gives it (`viewer-fork-parent-name` only): the beat
    /// holding the branch point, or (`true`) the beat before the gap it falls in.
    point: Option<(u64, bool)>,
}

#[derive(Clone, PartialEq, Debug)]
enum Shown {
    /// Nothing asked yet.
    Opening,
    /// No chat beside it to follow.
    NoChat,
    /// This Editor reads no memory, or the chat isn't in it (why).
    NotIn(String),
    /// Captured, not narrated yet: its messages.
    NotNarrated { messages: u64 },
    Ready { beats: u64, messages: u64, narrated: u64, ranks: Vec<(u64, Vec<Tile>)> },
    Failed(String),
}

fn colour(rank: u64) -> &'static str {
    match rank {
        0 => "var(--color-faint)",
        1..=4 => "var(--color-blue)",
        5..=16 => "color-mix(in srgb, var(--color-cyan) 45%, var(--color-green))",
        17..=64 => "var(--color-yellow)",
        65..=256 => "var(--color-purple)",
        _ => "var(--color-orange)",
    }
}

fn rank_name(rank: u64) -> String {
    if rank == 0 { "raw".into() } else { format!("r{rank}") }
}

fn num(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_i64().map(|i| i.max(0) as u64)).unwrap_or(0)
}

fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The fork point after the parent's name: " at beat N" in the parent's beats, or " after beat N" when the
/// branch point falls in a gap; nothing when the memory can't say.
fn fork_at_text(point: Option<(u64, bool)>) -> String {
    match point {
        Some((b, false)) => format!(" at beat {}", grouped(b)),
        Some((b, true)) => format!(" after beat {}", grouped(b)),
        None => String::new(),
    }
}

/// A fork's parent by name, never by its id in the memory ("the more confusing thing is the
/// reference of the source session"): the Editor's fork parent's name, else the name the chat list shows the
/// Editor's chat it is, else the memory's title for it, else "the parent conversation".
fn fork_name(gateway: Option<&str>, in_editor: Option<String>, parent: &Value) -> String {
    gateway
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .or(in_editor.filter(|n| !n.is_empty()))
        .or_else(|| Some(record_title(parent)).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| "the parent conversation".into())
}

/// The agent's own session id a memory id ends with (Claude's `<project folder>__<uuid>`, Codex's `…-<uuid>`).
fn agent_uuid(memory: &str) -> Option<&str> {
    let tail = memory.get(memory.len().checked_sub(36)?..)?;
    let uuid = tail.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
    uuid.then_some(tail)
}

fn record_title(rec: &Value) -> String {
    ["given_title", "title", "memory_title"].iter().find_map(|k| rec[*k].as_str().filter(|s| !s.is_empty())).unwrap_or("").to_owned()
}

/// The chat this pane follows: the focused pane's chat in its tab, else the last one it followed, else
/// the chat beside it (the one it was opened to the right of), else the first chat in the tab.
fn chat_in_tab(ctx: &PaneCtx, me: &str, last: Option<String>) -> Option<String> {
    let w = ctx.ws.read();
    // Its own tab's (a viewer in a hidden tab keeps following its tab's chat).
    let tab = pane_tab(&w, me)?;
    let focused = tab.focused.clone();
    if focused != me {
        if let Some(Some(sid)) = wsp::find(&tab, &focused) {
            if matches!(wsp::widget_of(&tab, &focused), Some(None)) {
                return Some(sid);
            }
        }
    }
    let panes = wsp::panes(&tab);
    if let Some(l) = last.filter(|l| panes.iter().any(|(_, s)| s.as_deref() == Some(l.as_str()))) {
        return Some(l);
    }
    if let Some(c) = wsp::chat_before(&tab, me) {
        return Some(c);
    }
    panes.into_iter().find_map(|(_, s)| s)
}

/// The blocks up to where the whole session's read stops (`end`, exclusive): none past it, the one across it
/// cut there. Until a read has said where it stops, all of them.
fn up_to(ranks: &[(u64, Vec<Tile>)], end: Option<u64>) -> Vec<(u64, Vec<Tile>)> {
    let Some(end) = end else { return ranks.to_vec() };
    ranks
        .iter()
        .map(|(r, tiles)| (*r, tiles.iter().filter(|t| t.lo < end).map(|t| Tile { hi: t.hi.min(end.saturating_sub(1)), ..t.clone() }).collect()))
        .collect()
}

/// The sessions a viewer pane's record keeps: none unlocked; locked, the one it names, else the one shown.
fn record_wanted(locked: bool, open: &[String], shown: Option<&str>) -> Vec<String> {
    match (locked, open.is_empty(), shown) {
        (false, _, _) => vec![],
        (true, false, _) => open.to_vec(),
        (true, true, Some(m)) => vec![m.to_owned()],
        (true, true, None) => vec![],
    }
}

#[allow(non_snake_case)]
pub fn DtHeadIcon(_: &WidgetProps) -> Element {
    rsx! { span { class: "text-purple", super::Glyph { name: "pyramid" } } }
}

/// The header: the session's name, its agent and how many beats it has.
#[allow(non_snake_case)]
pub fn DtTitle(props: WidgetProps) -> Element {
    let head = HEADS.read().get(&props.pane).cloned().unwrap_or_default();
    let title = if head.title.is_empty() { "Session viewer".to_owned() } else { head.title.clone() };
    rsx! {
        span { class: "pane-title dt-title min-w-0 truncate text-fg-strong font-semibold text-[14px]", title: "Session viewer · {title}", "{title}" }
        if let Some(b) = head.beats {
            span { class: "dt-beats hidden @[360px]:inline-flex shrink-0 items-center gap-1.5 h-6 px-[9px] rounded-xl border border-line2 bg-card text-fg-dim text-[11.5px] whitespace-nowrap",
                match (head.source.as_str(), crate::agents::viewer_kind(head.kind.clone(), &head.source)) {
                    (_, Some(kind)) => rsx! {
                        span { class: "dt-agent inline-flex", title: "{crate::agents::look(kind.clone()).name}", "data-agent": "{kind.key()}",
                            super::AgentIcon { kind, size: 14 }
                        }
                    },
                    ("", None) => rsx! {},
                    (other, None) => rsx! { span { class: "text-muted", "{other}" } },
                }
                "{grouped(b)} beats"
            }
        }
    }
}

#[allow(non_snake_case)]
pub fn DtViewerBody(props: WidgetProps) -> Element {
    let ctx = use_context::<PaneCtx>();
    let call = use_context::<MemoryCall>();
    let pane = props.pane.clone();
    let locked = pane_tab(&ctx.ws.read(), &pane).is_some_and(|t| wsp::locked(t, &pane));
    let kept: Option<String> = props.widget.as_ref().and_then(|w| w.open.first().cloned()).filter(|_| locked);

    // Safe-Share: a private project's chat is absent from the viewer of a window that is on.
    let gone = |c: &String| {
        let folder = ctx.sessions.read().sessions.iter().find(|e| e.session_id.0.as_ref() == c.as_str()).map(|e| e.folder.path.clone()).unwrap_or_default();
        crate::safeshare::absent(Some(c), &[&folder])
    };
    let kept = kept.filter(|c| !gone(c));
    let mut last_chat = use_signal(|| None::<String>);
    let chat = if kept.is_some() { None } else { chat_in_tab(&ctx, &pane, last_chat.peek().clone()).filter(|c| !gone(c)) };
    use_effect(use_reactive!(|(chat)| {
        if chat.is_some() && *last_chat.peek() != chat {
            last_chat.set(chat.clone());
        }
    }));

    let mut shown = use_signal(|| Shown::Opening);
    let mut memory = use_signal(|| None::<String>);
    let mut read = use_signal(|| None::<Result<Read, String>>);
    // Two calls on their way, each with its own flag: the session's blocks and the read. Only the newest of
    // each may set state or end its flag; an older answer is dropped (the pyramid's too).
    let mut pyr_loading = use_signal(|| false);
    let mut read_loading = use_signal(|| false);
    let loading = move || pyr_loading() || read_loading();
    let mut reads = use_signal(|| 0u32);
    // The newest blocks asked for: an older chat's answer never lands on the one now beside it.
    let mut pyr_asked = use_signal(|| 0u64);
    // The newest read asked for: an answer to an older ask is dropped, never drawn over a newer one.
    let mut asked = use_signal(|| 0u64);
    let budget = use_signal(|| 3000u32);
    let budget_shown = use_signal(|| None::<u32>);
    // Uniform on open, every time: nothing remembers a pane's form.
    let shape = use_signal(|| Shape::Uniform);
    // Rank target's building rank, the calculator's own default (r64); asked only with rank target.
    let build_rank = use_signal(|| 64u32);
    let mut window = use_signal(|| None::<(u64, u64)>);
    let mut focus_count = use_signal(|| 0u32);
    let mut fork = use_signal(|| None::<Fork>);
    // Where the read of the whole session stops (its window's end, as the memory's express answers it): the
    // pyramid draws nothing past it (a gap is the read's defined case, the read stops at the
    // last saved piece before an unsaved one, and the pyramid follows the same rule).
    let mut read_end = use_signal(|| None::<u64>);
    let was_focused = use_hook(|| Rc::new(RefCell::new(props.focused)));
    let focused = props.focused;
    use_effect(use_reactive!(|(focused)| {
        if focused && !*was_focused.borrow() {
            *focus_count.write() += 1;
        }
        *was_focused.borrow_mut() = focused;
    }));

    // The session: resolved from the chat (or kept), then its blocks, rank by rank.
    let target = kept.clone().map(|k| format!("m:{k}")).or_else(|| chat.clone().map(|c| format!("c:{c}")));
    let mem_now = memory.read().clone();
    let change_n = mem_now.as_ref().and_then(|m| CHANGES.read().get(m).copied()).unwrap_or(0);
    let pyramid_key = format!("{target:?}|{}|{change_n}", focus_count());
    let chat_parent: Option<(String, String)> = chat.clone().and_then(|c| {
        let idx = ctx.log_index.peek();
        idx.get(&agent_client_protocol_schema::v1::SessionId::new(c)).and_then(|l| l.entry.peek().parent.clone()).map(|p| (p.session_id.0.to_string(), p.name.clone()))
    });
    let chat_name = chat.clone().and_then(|c| {
        let idx = ctx.log_index.peek();
        idx.get(&agent_client_protocol_schema::v1::SessionId::new(c)).map(|l| l.entry.peek().shown_name())
    });
    // The chat's own agent, for the header (`agents-declare-route-and-label`).
    let chat_kind = chat.clone().and_then(|c| {
        let idx = ctx.log_index.peek();
        idx.get(&agent_client_protocol_schema::v1::SessionId::new(c)).map(|l| l.entry.peek().kind.clone())
    });
    let log_index = ctx.log_index;
    {
    let (call, pane_h) = (call.clone(), pane.clone());
    use_effect(use_reactive!(|(pyramid_key, target, chat_name, chat_parent, chat_kind)| {
        let _ = &pyramid_key;
        let (call, pane_h, target, chat_name, chat_parent, chat_kind) = (call.clone(), pane_h.clone(), target.clone(), chat_name.clone(), chat_parent.clone(), chat_kind.clone());
        *pyr_asked.write() += 1;
        let mine = *pyr_asked.peek();
        pyr_loading.set(true);
        spawn(async move {
            let stale = move || *pyr_asked.peek() != mine;
            if stale() {
                return;
            }
            // The fork line from the Editor's own record, until (or unless) the memory's record says more. Set
            // only when the session shown changes or an answer lands, never cleared for a read again of the same
            // one: clearing it on every read (focusing the pane is one) took Open the parent away between the
            // press and the click, so the click never landed.
            let chat_fork = chat_parent.clone().map(|(c, n)| Fork { memory: None, chat: Some(c), name: fork_name(Some(&n), None, &Value::Null), at_beat: None, point: None });
            let Some(target) = target else {
                fork.set(None);
                shown.set(Shown::NoChat);
                memory.set(None);
                read.set(None);
                *asked.write() += 1;
                read_loading.set(false);
                HEADS.write().remove(&pane_h);
                pyr_loading.set(false);
                return;
            };
            let mem_id = if let Some(m) = target.strip_prefix("m:") {
                Some(m.to_owned())
            } else {
                let chat = target.trim_start_matches("c:").to_owned();
                let got = ask(&call, MemoryRequest::Chat { chat }).await;
                if stale() {
                    return;
                }
                match got {
                    Ok(v) if v["store"].is_null() => {
                        shown.set(Shown::NotIn(v["why"].as_str().unwrap_or("this Editor reads no memory").to_owned()));
                        None
                    }
                    Ok(v) => match v["memory"].as_str() {
                        Some(m) => Some(m.to_owned()),
                        None => {
                            shown.set(Shown::NotIn(v["why"].as_str().unwrap_or("not captured yet").to_owned()));
                            None
                        }
                    },
                    Err(e) => {
                        shown.set(Shown::Failed(e));
                        None
                    }
                }
            };
            let Some(mem_id) = mem_id else {
                fork.set(chat_fork);
                memory.set(None);
                read.set(None);
                *asked.write() += 1;
                read_loading.set(false);
                HEADS.write().insert(pane_h.clone(), Head { title: chat_name.unwrap_or_default(), ..Default::default() });
                pyr_loading.set(false);
                return;
            };
            if memory.peek().as_deref() != Some(mem_id.as_str()) {
                // Another session: nothing of the last one's read or blocks stays on screen, and a read of the
                // last one still on its way is dropped (its answer, or its error, never lands on this one).
                shown.set(Shown::Opening);
                read.set(None);
                *asked.write() += 1;
                read_loading.set(false);
                memory.set(Some(mem_id.clone()));
                window.set(None);
                read_end.set(None);
                fork.set(chat_fork.clone());
            }
            let got = ask(&call, MemoryRequest::Pyramid { session: mem_id.clone() }).await;
            if stale() {
                return;
            }
            match got {
                Ok(v) if v["session"].is_null() => {
                    fork.set(chat_fork);
                    shown.set(Shown::NotIn(v["why"].as_str().unwrap_or("not captured yet").to_owned()));
                    read.set(None);
                    HEADS.write().insert(pane_h.clone(), Head { title: chat_name.unwrap_or_default(), ..Default::default() });
                }
                Ok(v) => {
                    let rec = &v["session"];
                    let beats = num(&rec["beats"]);
                    let messages = num(&rec["messages"]);
                    let narrated = rec["narrated_to"].as_i64().map(|n| (n + 1).max(0) as u64).unwrap_or(0);
                    let title = chat_name.filter(|n| !n.is_empty()).unwrap_or_else(|| record_title(rec));
                    let kind = chat_kind.clone().filter(|_| target.starts_with("c:"));
                    HEADS.write().insert(pane_h.clone(), Head { title, source: rec["source"].as_str().unwrap_or("").to_owned(), beats: Some(beats), kind });
                    let origin = rec["origin"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    let at_beat = rec["branch_point"].as_u64();
                    // The parent as the chat list shows it: the Editor's chat it is, when there is one.
                    let in_editor = origin.as_deref().and_then(agent_uuid).and_then(|u| {
                        log_index.peek().values().map(|l| l.entry.peek()).find(|e| e.owns(u)).map(|e| e.shown_name())
                    });
                    fork.set(match (origin, chat_parent.clone()) {
                        (None, None) => None,
                        (m, c) => Some(Fork {
                            name: fork_name(c.as_ref().map(|c| c.1.as_str()), in_editor, &v["parent"]),
                            memory: m,
                            chat: c.map(|c| c.0),
                            at_beat,
                            point: v["fork_at"]["beat"].as_u64().map(|b| (b, v["fork_at"]["after"].as_bool().unwrap_or(false))),
                        }),
                    });
                    if beats == 0 {
                        shown.set(Shown::NotNarrated { messages });
                        read.set(None);
                    } else {
                        let mut ranks: Vec<(u64, Vec<Tile>)> = v["ranks"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .iter()
                            .map(|r| {
                                let tiles = r["tiles"].as_array().cloned().unwrap_or_default().iter().map(|t| Tile { id: t["id"].as_str().unwrap_or("").to_owned(), lo: num(&t["lo"]), hi: num(&t["hi"]) }).collect();
                                (num(&r["rank"]), tiles)
                            })
                            .collect();
                        ranks.sort_by(|a, b| b.0.cmp(&a.0));
                        shown.set(Shown::Ready { beats, messages, narrated, ranks });
                    }
                }
                Err(e) => shown.set(Shown::Failed(e)),
            }
            pyr_loading.set(false);
        });
    }));
    }

    // The read: the memory's express of the session, or of the window, at the budget and shape.
    let ready = matches!(&*shown.read(), Shown::Ready { .. });
    let rank_asked = (shape() == Shape::RankTarget).then(|| build_rank());
    let express_key = format!("{:?}|{}|{:?}|{:?}|{:?}|{}|{}|{}", memory.read(), budget(), shape(), rank_asked, window(), change_n, focus_count(), ready);
    {
    let call = call.clone();
    use_effect(use_reactive!(|(express_key, ready)| {
        let _ = &express_key;
        // Any read still on its way is now older than what is shown: its answer is dropped.
        *asked.write() += 1;
        let mine = *asked.peek();
        if !ready {
            read_loading.set(false);
            return;
        }
        if let Some(mem_id) = memory.peek().clone() {
            let call = call.clone();
            let (b, s, w) = (*budget.peek(), *shape.peek(), *window.peek());
            let r_build = (s == Shape::RankTarget).then(|| *build_rank.peek());
            read_loading.set(true);
            spawn(async move {
                let r = ask(&call, MemoryRequest::Express { session: mem_id.clone(), budget: b, shape: s, start: w.map(|w| w.0 as u32), end: w.map(|w| w.1 as u32), build_rank: r_build }).await;
                // A newer ask (or another session) owns the state and the flag now.
                if *asked.peek() != mine || memory.peek().as_deref() != Some(mem_id.as_str()) {
                    return;
                }
                let r = r.and_then(|v| {
                    let ex = &v["express"];
                    if ex.is_null() {
                        return Err("the memory has no read of it".to_owned());
                    }
                    let parts: HashMap<String, Option<String>> = ex["parts"].as_array().cloned().unwrap_or_default().iter().map(|p| (p["id"].as_str().unwrap_or("").to_owned(), p["text"].as_str().map(str::to_owned))).collect();
                    let blocks = ex["cover"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|c| {
                            let id = c["id"].as_str().unwrap_or("").to_owned();
                            Block { text: parts.get(&id).cloned().flatten(), id, rank: num(&c["rank"]), index: num(&c["index"]), lo: num(&c["lo"]), hi: num(&c["hi"]) }
                        })
                        .collect();
                    let win = ex["window"].as_array().map(|a| (num(&a[0]), num(&a[1]))).unwrap_or((0, 0));
                    let warnings = ex["warnings"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                    Ok(Read { blocks, text: ex["text"].as_str().unwrap_or("").to_owned(), window: win, warnings })
                });
                if let (None, Ok(rd)) = (w, &r) {
                    read_end.set(Some(rd.window.1));
                }
                read.set(Some(r));
                *reads.write() += 1;
                read_loading.set(false);
            });
        } else {
            read_loading.set(false);
        }
    }));
    }

    // Locked: the pane keeps its session as its record; unlocked, it follows again.
    // Once the record names a session it is the pane's: what is shown only fills an empty one (the moment a
    // following pane is locked) and never overwrites a named one. Open the parent writes the parent and the
    // lock together while the fork is still shown; writing the shown fork back over the record made the
    // record and the shown session chase each other (fork, parent, fork, …), each turn a read of the memory
    // (~4,770 reads of each in 8 minutes, and production's memory grew to 32 GB).
    {
        let ws = ctx.ws;
        let pane = pane.clone();
        let open = props.widget.as_ref().map(|w| w.open.clone()).unwrap_or_default();
        let folder = props.widget.as_ref().map(|w| w.folder.clone()).unwrap_or_default();
        let want = record_wanted(locked, &open, memory.read().as_deref());
        use_effect(use_reactive!(|(want, open)| {
            if want != open {
                let mut ws = ws;
                let mut w = ws.write();
                if let Some(tab) = pane_tab_mut(&mut w, &pane) {
                    wsp::set_widget(tab, &pane, Some(PaneWidget { kind: wire::WidgetKind::new("dt"), folder: folder.clone(), open: want.clone(), at: None }));
                }
            }
        }));
    }

    let state_name = match &*shown.read() {
        Shown::Opening => "opening",
        Shown::NoChat => "no-chat",
        Shown::NotIn(_) => "not-in-memory",
        Shown::NotNarrated { .. } => "not-narrated",
        Shown::Ready { .. } => "ready",
        Shown::Failed(_) => "failed",
    };
    let mem_attr = memory.read().clone().unwrap_or_default();
    let read_now = read.read().clone();
    let win_attr = match &read_now {
        Some(Ok(r)) => format!("{}-{}", r.window.0, r.window.1),
        _ => String::new(),
    };

    let body = match shown.read().clone() {
        Shown::Opening => rsx! { div { class: "dt-empty flex-1 grid place-items-center text-faint text-[13px]", "Reading the memory…" } },
        Shown::NoChat => rsx! { div { class: "dt-empty flex-1 grid place-items-center text-faint text-[13px]", "Open a chat beside it" } },
        Shown::NotIn(why) => rsx! {
            div { class: "dt-empty flex-1 grid place-items-center",
                div { class: "flex flex-col items-center gap-1.5 text-center px-6",
                    div { class: "text-fg text-[14px] font-semibold", "Not in the memory" }
                    if !why.is_empty() { div { class: "dt-why text-muted text-[12.5px]", "{why}" } }
                    ForkLine { pane: props.pane.clone(), fork }
                }
            }
        },
        Shown::Failed(e) => rsx! { div { class: "dt-empty flex-1 grid place-items-center text-red text-[13px] px-6 text-center", "{e}" } },
        Shown::NotNarrated { messages } => rsx! {
            div { class: "dt-scroll flex-1 min-h-0 overflow-y-auto p-3 @[560px]:p-4 flex flex-col gap-3",
                ForkLine { pane: props.pane.clone(), fork }
                section { class: "dt-card rounded-[10px] border border-line2 bg-panel p-3.5",
                    div { class: "dt-label text-[11px] font-semibold tracking-[0.08em] uppercase text-muted", "Pyramid" }
                    div { class: "flex items-center gap-2 mt-2",
                        span { class: "w-9 shrink-0 text-right font-mono text-[11px] text-faint", "raw" }
                        div { class: "dt-row relative flex-1 h-7 rounded-[4px] border border-dashed border-line2 flex items-center px-2.5 text-[12px] text-fg-dim", "data-rank": "0",
                            "{grouped(messages)} messages · none narrated yet"
                        }
                    }
                }
            }
        },
        Shown::Ready { beats, messages, narrated, ranks } => {
            let r = read_now.clone();
            rsx! {
                div { class: "dt-scroll flex-1 min-h-0 overflow-y-auto p-3 @[560px]:p-4 flex flex-col gap-3",
                    ForkLine { pane: props.pane.clone(), fork }
                    Controls { beats, budget, budget_shown, shape, build_rank, window }
                    Pyramid { beats, messages, narrated, ranks: up_to(&ranks, read_end()), read: r.clone().and_then(|x| x.ok()), window }
                    match r {
                        Some(Ok(rd)) => rsx! {
                            Cache { read: rd.clone(), ranks: ranks.iter().map(|x| x.0).collect::<Vec<u64>>(), reading: read_loading() }
                            Summary { read: rd }
                        },
                        Some(Err(e)) => rsx! { div { class: "dt-card rounded-[10px] border border-line2 bg-panel p-3.5 text-red text-[12.5px]", "{e}" } },
                        None => rsx! {},
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "dt-viewer flex-1 min-h-0 min-w-0 flex flex-col bg-bg",
            "data-state": state_name,
            "data-memory": "{mem_attr}",
            "data-budget": "{budget}",
            "data-shape": shape().mode(),
            "data-build-rank": if shape() == Shape::RankTarget { build_rank().to_string() } else { String::new() },
            "data-window": "{win_attr}",
            "data-loading": if loading() { "yes" } else { "no" },
            "data-read": "{reads}",
            {body}
        }
    }
}

/// A fork's line: where its history comes from, and Open, which keeps this pane on the parent (locked;
/// unlocking follows the chat again).
#[component]
fn ForkLine(pane: String, fork: Signal<Option<Fork>>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let call = use_context::<MemoryCall>();
    let mut why = use_signal(|| None::<String>);
    let Some(f) = fork() else { return rsx! {} };
    let at = fork_at_text(f.point);
    let open = {
        let f = f.clone();
        move |_| {
            let (f, call, pane) = (f.clone(), call.clone(), pane.clone());
            let ws = ctx.ws;
            spawn(async move {
                let mem = match (f.memory.clone(), f.chat.clone()) {
                    (Some(m), _) => Some(m),
                    (None, Some(chat)) => match ask(&call, MemoryRequest::Chat { chat }).await {
                        Ok(v) => v["memory"].as_str().map(str::to_owned),
                        // Its own words (a busy memory says so), never "not in the memory".
                        Err(e) => {
                            why.set(Some(e));
                            return;
                        }
                    },
                    _ => None,
                };
                let Some(mem) = mem else {
                    why.set(Some("the parent isn't in the memory yet".into()));
                    return;
                };
                let mut ws = ws;
                let mut w = ws.write();
                let Some(tab) = pane_tab_mut(&mut w, &pane) else { return };
                let folder = wsp::widget_of(tab, &pane).flatten().map(|w| w.folder).unwrap_or_default();
                wsp::set_widget(tab, &pane, Some(PaneWidget { kind: wire::WidgetKind::new("dt"), folder, open: vec![mem], at: None }));
                wsp::set_locked(tab, &pane, true);
            });
        }
    };
    rsx! {
        div { class: "dt-fork flex flex-wrap items-center gap-2 text-[12.5px] text-fg-dim",
            "data-parent": f.memory.clone().unwrap_or_default(),
            span { "Forked from " span { class: "text-fg-strong font-semibold", "{f.name}" } "{at}" }
            if f.memory.is_none() { span { class: "text-faint", "· the memory holds only what came after the fork" } }
            button { class: "dt-fork-open h-6 px-2.5 rounded-[6px] border border-line2 bg-card text-fg-dim text-[12px] cursor-pointer hover:border-blue hover:text-fg",
                onclick: open,
                "Open the parent"
            }
            if let Some(w) = why() { span { class: "text-yellow", "{w}" } }
        }
    }
}

/// Budget, start and end, and uniform, recent or rank target (with its building rank). Letting go of a
/// slider reads again.
#[component]
fn Controls(beats: u64, budget: Signal<u32>, budget_shown: Signal<Option<u32>>, shape: Signal<Shape>, build_rank: Signal<u32>, window: Signal<Option<(u64, u64)>>) -> Element {
    let mut build_rank = build_rank;
    let mut budget = budget;
    let mut budget_shown = budget_shown;
    let mut shape = shape;
    let mut window = window;
    let (start, end) = window().unwrap_or((0, beats));
    let mut start_shown = use_signal(|| None::<u64>);
    let mut end_shown = use_signal(|| None::<u64>);
    let b_now = budget_shown().unwrap_or(budget());
    let s_now = start_shown().unwrap_or(start);
    let e_now = end_shown().unwrap_or(end);
    // The slider spans twice what is set (at least 20k), so it never stops you: a typed budget rescales it.
    let slider_max = budget().saturating_mul(2).max(20_000);
    let mut set_window = move |s: u64, e: u64| {
        let (s, e) = (s.min(e), e.max(s));
        window.set(if s == 0 && e == beats { None } else if s == e { Some((s, (s + 1).min(beats))) } else { Some((s, e)) });
    };
    rsx! {
        div { class: "dt-controls flex flex-wrap items-center gap-x-3.5 gap-y-2 text-[12.5px] text-fg-dim",
            label { class: "dt-budget flex items-center gap-2",
                "Budget"
                input { r#type: "range", class: "dt-range w-16 @[640px]:w-24 accent-[var(--color-blue)]", min: "250", max: "{slider_max}", step: "250", value: "{b_now}",
                    oninput: move |e: FormEvent| budget_shown.set(e.value().parse().ok()),
                    onchange: move |e: FormEvent| {
                        if let Ok(v) = e.value().parse::<u32>() { budget.set(v.max(1)); }
                        budget_shown.set(None);
                    },
                }
                input { r#type: "number", class: "dt-budget-value w-[72px] h-6 px-1.5 rounded-[5px] border border-line2 hover:border-fg-dim focus:border-blue bg-card text-fg-strong font-semibold tabular-nums text-[12.5px] outline-none", min: "1", step: "250", value: "{b_now}", "aria-label": "Budget in tokens",
                    onchange: move |e: FormEvent| if let Ok(v) = e.value().parse::<u32>() { budget.set(v.max(1)); budget_shown.set(None); },
                }
            }
            label { class: "dt-start flex items-center gap-2",
                "Start"
                input { r#type: "range", class: "dt-range w-14 @[640px]:w-20 accent-[var(--color-blue)]", min: "0", max: "{beats}", step: "1", value: "{s_now}",
                    oninput: move |e: FormEvent| start_shown.set(e.value().parse().ok()),
                    onchange: move |e: FormEvent| { if let Ok(v) = e.value().parse::<u64>() { set_window(v, end); } start_shown.set(None); },
                }
                input { r#type: "number", class: "dt-start-value w-[60px] h-6 px-1.5 rounded-[5px] border border-line2 hover:border-fg-dim focus:border-blue bg-card text-fg-strong font-semibold tabular-nums text-[12.5px] outline-none", min: "0", max: "{beats}", value: "{s_now}", "aria-label": "Start beat",
                    onchange: move |e: FormEvent| if let Ok(v) = e.value().parse::<u64>() { set_window(v.min(beats), end); start_shown.set(None); },
                }
            }
            label { class: "dt-end flex items-center gap-2",
                "End"
                input { r#type: "range", class: "dt-range w-14 @[640px]:w-20 accent-[var(--color-blue)]", min: "0", max: "{beats}", step: "1", value: "{e_now}",
                    oninput: move |e: FormEvent| end_shown.set(e.value().parse().ok()),
                    onchange: move |e: FormEvent| { if let Ok(v) = e.value().parse::<u64>() { set_window(start, v); } end_shown.set(None); },
                }
                input { r#type: "number", class: "dt-end-value w-[60px] h-6 px-1.5 rounded-[5px] border border-line2 hover:border-fg-dim focus:border-blue bg-card text-fg-strong font-semibold tabular-nums text-[12.5px] outline-none", min: "0", max: "{beats}", value: "{e_now}", "aria-label": "End beat",
                    onchange: move |e: FormEvent| if let Ok(v) = e.value().parse::<u64>() { set_window(start, v.min(beats)); end_shown.set(None); },
                }
            }
            div { class: "dt-shape inline-flex rounded-[7px] border border-line2 bg-card p-0.5",
                for s in [Shape::Uniform, Shape::Recent, Shape::RankTarget] {
                    button { class: "h-6 px-2.5 rounded-[5px] text-[12px] cursor-pointer",
                        class: if shape() == s { "bg-raised text-fg-strong font-semibold" } else { "text-fg-dim hover:text-fg" },
                        "data-shape": s.mode(),
                        onclick: move |_| shape.set(s),
                        "{s.label()}"
                    }
                }
            }
            if shape() == Shape::RankTarget {
                label { class: "dt-build flex items-center gap-2",
                    "Building rank"
                    select { class: "dt-build-rank h-6 px-1 rounded-[5px] border border-line2 hover:border-fg-dim focus:border-blue bg-card text-fg-strong font-semibold tabular-nums text-[12.5px] outline-none cursor-pointer",
                        "aria-label": "Building rank",
                        value: "{build_rank}",
                        onchange: move |e: FormEvent| if let Ok(v) = e.value().parse::<u32>() { build_rank.set(v); },
                        for r in [4u32, 16, 64, 256] {
                            option { value: "{r}", selected: build_rank() == r, "r{r}" }
                        }
                    }
                }
            }
            if window().is_some() {
                button { class: "dt-whole h-6 px-2.5 rounded-[6px] border border-line2 bg-card text-fg-dim text-[12px] cursor-pointer hover:border-blue hover:text-fg",
                    onclick: move |_| window.set(None),
                    "Whole session"
                }
            }
        }
    }
}

const ROW_H: f64 = 22.0;

/// One tick per beat on the raw row.
fn raw_ticks(beats: u64) -> String {
    (0..beats).map(|i| format!("M{}.5 0v1", i)).collect::<Vec<_>>().join("")
}

/// One row per rank, coarse on top, on the session's beats; closed blocks solid, partial ones dashed; a
/// red bar under each block the read takes. Drag across it, or click a block, to read that part.
#[component]
fn Pyramid(beats: u64, messages: u64, narrated: u64, ranks: Vec<(u64, Vec<Tile>)>, read: Option<Read>, window: Signal<Option<(u64, u64)>>) -> Element {
    let mut window = window;
    let mut track = use_signal(|| None::<web_sys::Element>);
    let mut press = use_signal(|| None::<(f64, f64)>);
    let mut drag = use_signal(|| None::<(u64, u64)>);
    let mut track_w = use_signal(|| 0.0f64);
    let n = beats.max(1) as f64;
    let rows: Vec<u64> = ranks.iter().map(|r| r.0).chain(std::iter::once(0)).collect();
    let rows_n = rows.len();
    let pct = move |b: u64| (b as f64 / n * 100.0).clamp(0.0, 100.0);
    let at = move |x: f64| -> Option<u64> {
        let r = track.peek().as_ref()?.get_bounding_client_rect();
        (r.width() > 0.0).then(|| (((x - r.left()) / r.width()).clamp(0.0, 1.0) * n).round() as u64)
    };
    // A drag's ends land on the edges of the finest blocks at least 4 px wide here (the the memory service's own
    // tiles), so a span can be picked exactly however many beats a pixel holds; the raw beats when wide.
    let edges: Rc<Vec<u64>> = {
        let px = track_w() / n;
        let mut fine: Vec<&(u64, Vec<Tile>)> = ranks.iter().collect();
        fine.sort_by_key(|r| r.0);
        let mut e: Vec<u64> = if px >= 4.0 || px == 0.0 {
            (0..=beats).collect()
        } else {
            fine.iter().find(|r| r.0 as f64 * px >= 4.0).or(fine.last()).map(|r| r.1.iter().flat_map(|t| [t.lo, (t.hi + 1).min(beats)]).collect()).unwrap_or_default()
        };
        e.extend([0, beats]);
        e.sort();
        e.dedup();
        Rc::new(e)
    };
    let snap = {
        let edges = edges.clone();
        move |b: u64| -> u64 { edges.iter().copied().min_by_key(|e| e.abs_diff(b)).unwrap_or(b) }
    };
    let snap_up = snap.clone();
    let row_at = move |y: f64| -> Option<usize> {
        let r = track.peek().as_ref()?.get_bounding_client_rect();
        let i = ((y - r.top()) / r.height() * rows_n as f64).floor();
        (i >= 0.0 && (i as usize) < rows_n).then_some(i as usize)
    };
    let marks: Vec<Block> = read.as_ref().map(|r| r.blocks.clone()).unwrap_or_default();
    let sel = drag().or(window());
    let ranks_c = ranks.clone();
    let rows_c = rows.clone();
    rsx! {
        section { class: "dt-card dt-pyramid rounded-[10px] border border-line2 bg-panel p-3.5",
            div { class: "dt-label text-[11px] font-semibold tracking-[0.08em] uppercase text-muted", "Pyramid" }
            div { class: "flex gap-2 mt-2",
                div { class: "flex flex-col shrink-0 w-9",
                    for r in rows.iter() {
                        div { class: "font-mono text-[11px] text-right leading-none flex items-center justify-end", height: "{ROW_H}px", color: colour(*r), "{rank_name(*r)}" }
                    }
                }
                div { class: "dt-track relative flex-1 min-w-0 select-none touch-none cursor-crosshair",
                    "data-n": "{beats}",
                    style: "height: {ROW_H * rows_n as f64}px",
                    onmounted: move |e: MountedEvent| {
                        use dioxus::web::WebEventExt;
                        let el: web_sys::Element = e.as_web_event();
                        track_w.set(el.get_bounding_client_rect().width());
                        track.set(Some(el));
                    },
                    onresize: move |e: ResizeEvent| {
                        if let Ok(sz) = e.get_border_box_size() {
                            track_w.set(sz.width);
                        }
                    },
                    onpointerdown: move |e: PointerEvent| {
                        use dioxus::web::WebEventExt;
                        let c = e.client_coordinates();
                        if let Some(el) = track.peek().as_ref() {
                            let _ = el.set_pointer_capture(e.as_web_event().pointer_id());
                        }
                        press.set(Some((c.x, c.y)));
                        if let Some(b) = at(c.x) { drag.set(Some((b, b))); }
                    },
                    onpointermove: move |e: PointerEvent| {
                        let Some((x0, _)) = *press.peek() else { return };
                        let c = e.client_coordinates();
                        if (c.x - x0).abs() < 4.0 { return; }
                        if let (Some(a), Some(b)) = (at(x0), at(c.x)) { drag.set(Some((snap(a.min(b)), snap(a.max(b))))); }
                    },
                    onpointerup: move |e: PointerEvent| {
                        let Some((x0, y0)) = press.take() else { return };
                        drag.set(None);
                        let c = e.client_coordinates();
                        if (c.x - x0).abs() >= 4.0 {
                            if let (Some(a), Some(b)) = (at(x0), at(c.x)) {
                                let (lo, hi) = (snap_up(a.min(b)), snap_up(a.max(b)));
                                if hi > lo { window.set(if lo == 0 && hi == beats { None } else { Some((lo, hi)) }); }
                            }
                            return;
                        }
                        // A click: the block under it, in its row, takes its span.
                        let Some(i) = row_at(y0) else { return };
                        let Some(r) = track.peek().as_ref().map(|t| t.get_bounding_client_rect()) else { return };
                        let beat = (((x0 - r.left()) / r.width()).clamp(0.0, 1.0) * n).floor() as u64;
                        let rank = rows_c[i];
                        if rank == 0 {
                            window.set(Some((beat.min(beats - 1), beat.min(beats - 1) + 1)));
                        } else if let Some(t) = ranks_c.iter().find(|x| x.0 == rank).and_then(|x| x.1.iter().find(|t| t.lo <= beat && beat <= t.hi)) {
                            window.set(Some((t.lo, (t.hi + 1).min(beats))));
                        }
                    },
                    onpointercancel: move |_| { press.set(None); drag.set(None); },
                    for (i, (rank, tiles)) in ranks.iter().enumerate() {
                        div { key: "r{rank}", class: "dt-row absolute inset-x-0", "data-rank": "{rank}", top: "{ROW_H * i as f64}px", height: "{ROW_H}px",
                            for t in tiles.iter() {
                                {
                                    let partial = t.hi + 1 - t.lo < *rank;
                                    let col = colour(*rank);
                                    let fill = if partial { format!("color-mix(in srgb, {col} 22%, transparent)") } else { col.to_owned() };
                                    let edge = if partial { format!("1px dashed {col}") } else { "none".to_owned() };
                                    rsx! {
                                        div { key: "{t.id}", class: "dt-block absolute top-[3px] rounded-[3px]",
                                            "data-lo": "{t.lo}", "data-hi": "{t.hi}", "data-partial": if partial { "yes" } else { "no" },
                                            title: "{rank_name(*rank)} · beats {t.lo}–{t.hi}",
                                            left: "calc({pct(t.lo)}% + 1px)", width: "max(calc({pct(t.hi + 1) - pct(t.lo)}% - 2px), 1px)", height: "{ROW_H - 9.0}px", background: "{fill}", border: "{edge}",
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "dt-row absolute inset-x-0", "data-rank": "0", top: "{ROW_H * ranks.len() as f64}px", height: "{ROW_H}px",
                        // One tick per beat while a beat is 3 px or more; denser, the beats make one band.
                        if track_w() / n >= 3.0 {
                            svg { class: "absolute inset-x-0 top-[3px] w-full opacity-80", height: "{ROW_H - 9.0}px", color: "var(--color-faint)",
                                view_box: "0 0 {beats.max(1)} 1", preserve_aspect_ratio: "none", "aria-hidden": "true",
                                path { d: "{raw_ticks(beats)}", stroke: "currentColor", stroke_width: "1", "vector-effect": "non-scaling-stroke" }
                            }
                        } else {
                            div { class: "absolute inset-x-0 top-[3px] rounded-[3px] opacity-60", height: "{ROW_H - 9.0}px", background: "var(--color-faint)" }
                        }
                    }
                    for (k, m) in marks.iter().enumerate() {
                        {
                            let i = rows.iter().position(|r| *r == m.rank).unwrap_or(rows_n - 1);
                            rsx! {
                                div { key: "m{k}-{m.id}", class: "dt-mark absolute h-[3px] rounded-full bg-red pointer-events-none",
                                    "data-rank": "{m.rank}", "data-lo": "{m.lo}", "data-hi": "{m.hi}",
                                    top: "{ROW_H * i as f64 + ROW_H - 4.0}px", left: "calc({pct(m.lo)}% + 1px)", width: "max(calc({pct(m.hi + 1) - pct(m.lo)}% - 2px), 2px)",
                                }
                            }
                        }
                    }
                    if let Some((lo, hi)) = sel {
                        div { class: "dt-selection absolute inset-y-[-3px] rounded-[4px] border border-dashed border-blue/70 bg-blue/10 pointer-events-none",
                            left: "{pct(lo)}%", width: "{pct(hi) - pct(lo)}%",
                        }
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-x-4 gap-y-1 mt-3 text-[11.5px] text-muted",
                span { class: "inline-flex items-center gap-1.5", span { class: "size-2.5 rounded-[2px] bg-blue" } "closed" }
                span { class: "inline-flex items-center gap-1.5", span { class: "size-2.5 rounded-[2px] border border-dashed border-blue bg-blue/20" } "partial" }
                span { class: "inline-flex items-center gap-1.5", span { class: "w-3.5 h-[3px] rounded-full bg-red" } "in this read" }
                span { class: "dt-raw-count ml-auto tabular-nums", "{grouped(beats)} beats · {grouped(narrated)} of {grouped(messages)} messages narrated" }
            }
        }
    }
}

/// The read's warnings (the design rule 5 for Rank target): the lines to show under the READ card's
/// header, each warning the express answer carries, as it gives it.
fn read_warnings(warnings: &[String]) -> Vec<String> {
    warnings.iter().map(|w| w.trim()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// The lines [`read_warnings`] gives, plainly, one each, amber like the page's other warnings; nothing when empty.
#[component]
fn ReadWarnings(lines: Vec<String>) -> Element {
    if lines.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "dt-read-warnings flex flex-col gap-0.5 mt-1.5",
            for (k, w) in lines.iter().enumerate() {
                div { key: "w{k}", class: "dt-read-warning text-yellow text-[12px] leading-[1.45] whitespace-pre-wrap break-words", "{w}" }
            }
        }
    }
}

/// The read as the original calculator's cache view: one bar per block, oldest left, height by rank.
#[component]
fn Cache(read: Read, ranks: Vec<u64>, reading: bool) -> Element {
    let mut levels: Vec<u64> = ranks.clone();
    levels.push(0);
    levels.sort();
    levels.dedup();
    let h = |r: u64| 18.0 + 14.0 * levels.iter().position(|x| *x == r).unwrap_or(0) as f64;
    let range = format!("beats {}–{}", read.window.0, read.window.1);
    rsx! {
        // While a newer read is on its way the one shown is not the answer to the settings: it dims and says so
        // (memory's report).
        section { class: "dt-card dt-read rounded-[10px] border border-line2 bg-panel p-3.5", "data-reading": if reading { "yes" } else { "no" },
            div { class: "flex items-baseline gap-2",
                span { class: "dt-label text-[11px] font-semibold tracking-[0.08em] uppercase text-muted", "Read" }
                span { class: "text-fg-strong font-semibold text-[13px]", "{read.blocks.len()}" }
                span { class: "text-fg-dim text-[12.5px]", "blocks · {range}" }
                if reading {
                    span { class: "dt-reading ml-auto text-[12px] text-fg-dim", "Reading…" }
                }
            }
            ReadWarnings { lines: read_warnings(&read.warnings) }
            div { class: if reading { "dt-cache flex flex-wrap items-end gap-x-1.5 gap-y-2 mt-3 opacity-40 transition-opacity" } else { "dt-cache flex flex-wrap items-end gap-x-1.5 gap-y-2 mt-3 transition-opacity" },
                for (k, b) in read.blocks.iter().enumerate() {
                    div { key: "b{k}-{b.id}", class: "flex flex-col items-center gap-1 w-[60px]",
                        div { class: "dt-bar w-full rounded-[3px] flex items-start justify-center pt-0.5 font-mono text-[10.5px] text-bg font-semibold",
                            "data-rank": "{b.rank}", "data-lo": "{b.lo}", "data-hi": "{b.hi}",
                            title: "{rank_name(b.rank)} #{b.index} · beats {b.lo}–{b.hi}",
                            height: "{h(b.rank)}px", background: colour(b.rank),
                            "{rank_name(b.rank)}"
                        }
                        span { class: "font-mono text-[10px] text-muted tabular-nums whitespace-nowrap", if b.lo == b.hi { "{b.lo}" } else { "{b.lo}–{b.hi}" } }
                    }
                }
            }
        }
    }
}

/// The text that read gives back, with Copy; each block's part under its own coloured edge.
#[component]
fn Summary(read: Read) -> Element {
    let mut copied = use_signal(|| false);
    let text = read.text.clone();
    rsx! {
        section { class: "dt-card dt-summary rounded-[10px] border border-line2 bg-panel p-3.5", "data-text": "{read.text}",
            div { class: "flex items-center gap-2",
                span { class: "dt-label text-[11px] font-semibold tracking-[0.08em] uppercase text-muted", "Summary" }
                span { class: "text-fg-dim text-[12.5px]", "{read.blocks.len()} parts" }
                button { class: "dt-copy ml-auto h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue",
                    onclick: move |_| {
                        if let Some(w) = web_sys::window() {
                            let _ = w.navigator().clipboard().write_text(&crate::safeshare::copy_text(text.clone()));
                        }
                        copied.set(true);
                        spawn(async move {
                            crate::clock::sleep_ms(1400).await;
                            copied.set(false);
                        });
                    },
                    if copied() { "Copied" } else { "Copy" }
                }
            }
            div { class: "flex flex-col gap-3 mt-3",
                for (k, b) in read.blocks.iter().enumerate() {
                    div { key: "p{k}-{b.id}", class: "dt-part pl-3 border-l-[3px]", "data-id": "{b.id}", border_color: colour(b.rank),
                        div { class: "text-[11.5px] mb-1",
                            span { class: "font-semibold", color: colour(b.rank), "{rank_name(b.rank).to_uppercase()} #{b.index}" }
                            span { class: "text-muted", " · beats {b.lo}–{b.hi}" }
                        }
                        div { class: "text-[13px] leading-[1.6] text-fg whitespace-pre-wrap break-words", {b.text.clone().unwrap_or_default()} }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{agent_uuid, fork_at_text, fork_name, record_wanted};
    use serde_json::Value;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    /// Open the parent locks the pane on the parent while the fork is still shown. The record keeps
    /// the parent; the shown fork never writes itself back over it (that was the fork/parent loop).
    /// A fork's line names its parent, never its id in the memory: the Editor's fork parent, else the
    /// Editor's chat it is, else the memory's title, else "the parent conversation".
    #[test]
    fn a_forks_parent_is_named_never_its_memory_id() {
        let id = "-data-home-user-Projects-Proto-workspace__12345678-0000-41a7-bf46-000000000001";
        let rec = serde_json::json!({ "given_title": "Pioneer UX Datalake and Memory", "title": "Pioneer UX Datalake and Memory", "memory_title": "Code view" });
        assert_eq!(fork_name(Some("Supervisor"), Some("Chat".into()), &rec), "Supervisor");
        assert_eq!(fork_name(Some(""), Some("Chat".into()), &rec), "Chat");
        assert_eq!(fork_name(None, None, &rec), "Pioneer UX Datalake and Memory");
        assert_eq!(fork_name(None, None, &serde_json::json!({ "memory_title": "Code view" })), "Code view");
        assert_eq!(fork_name(None, None, &Value::Null), "the parent conversation");
        // The fork point: the parent's beat, or the beat before a gap.
        assert_eq!(fork_at_text(Some((1128, false))), " at beat 1,128");
        assert_eq!(fork_at_text(Some((8, true))), " after beat 8");
        assert_eq!(fork_at_text(None), "");
        assert_eq!(agent_uuid(id), Some("12345678-0000-41a7-bf46-000000000001"));
        assert_eq!(agent_uuid("rollout-2026-12-01T10-00-00-0199a1b2-0000-7e5f-8a9b-000000000002"), Some("0199a1b2-0000-7e5f-8a9b-000000000002"));
        assert_eq!(agent_uuid("short"), None);
        assert_eq!(agent_uuid("proj__not-a-uuid-at-all-just-thirty-six-c"), None);
    }

    #[test]
    fn a_locked_record_naming_a_session_is_never_overwritten_by_the_one_shown() {
        assert_eq!(record_wanted(true, &v(&["parent"]), Some("fork")), v(&["parent"]));
        assert_eq!(record_wanted(true, &v(&["parent"]), Some("parent")), v(&["parent"]));
        assert_eq!(record_wanted(true, &v(&["parent"]), None), v(&["parent"]));
    }

    #[test]
    fn locking_a_following_pane_keeps_the_session_shown_and_unlocking_clears_it() {
        assert_eq!(record_wanted(true, &[], Some("chat")), v(&["chat"]));
        assert_eq!(record_wanted(true, &[], None), Vec::<String>::new());
        assert_eq!(record_wanted(false, &v(&["parent"]), Some("parent")), Vec::<String>::new());
        assert_eq!(record_wanted(false, &[], Some("chat")), Vec::<String>::new());
    }

    #[test]
    fn the_pyramid_draws_nothing_past_where_the_read_stops() {
        use super::{Tile, up_to};
        let t = |lo: u64, hi: u64| Tile { id: format!("{lo}"), lo, hi };
        let ranks = vec![(16, vec![t(0, 15), t(16, 31), t(32, 39)]), (4, vec![t(0, 3), t(4, 7), t(8, 11), t(12, 15), t(16, 19), t(20, 23)])];
        assert_eq!(up_to(&ranks, None), ranks);
        let cut = up_to(&ranks, Some(18));
        assert_eq!(cut[0].1, vec![t(0, 15), Tile { id: "16".into(), lo: 16, hi: 17 }]);
        assert_eq!(cut[1].1.iter().map(|x| (x.lo, x.hi)).collect::<Vec<_>>(), vec![(0, 3), (4, 7), (8, 11), (12, 15), (16, 17)]);
        assert_eq!(up_to(&ranks, Some(40)), ranks);
    }

    /// The read's warnings (rule 5 for Rank target): each warning as the memory gives it, none when it gives none.
    #[test]
    fn the_read_card_shows_its_warnings() {
        use super::read_warnings;
        let over = "over the token max: exchanges 0-1882 at r64, the coarsest this read may be, are 9,614 tokens, more than the 7,000 asked".to_owned();
        let cut = "truncated: the read was cut to the 7,000 tokens asked; it begins at exchange 512".to_owned();
        // None.
        assert!(read_warnings(&[]).is_empty());
        assert!(read_warnings(&["".to_owned(), "  ".to_owned()]).is_empty());
        // One.
        assert_eq!(read_warnings(&[cut.clone()]), vec![cut.clone()]);
        // Several, in the memory's order.
        assert_eq!(read_warnings(&[over.clone(), cut.clone()]), vec![over.clone(), cut.clone()]);
    }

    /// The record and the session shown settle: whatever is shown while the parent loads, the record asked
    /// for stays the parent, so the pane reads it and nothing else.
    #[test]
    fn open_the_parent_settles_on_the_parent() {
        let mut open = v(&["parent"]);
        for shown in [Some("fork"), None, Some("parent"), Some("parent")] {
            let want = record_wanted(true, &open, shown);
            if want != open {
                open = want;
            }
            assert_eq!(open, v(&["parent"]), "shown {shown:?}");
        }
    }
}
