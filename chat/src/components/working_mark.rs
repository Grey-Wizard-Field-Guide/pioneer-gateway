//! The working mark: on the composer's top edge, while the chat's agent is busy. A ring
//! turning in the agent's colour round its icon, what it is doing now ("Reading run.py", "2
//! sub-agents working") and the turn's time; waiting on you, a still amber mark that takes you to
//! the gate. Nothing when the chat is idle, done or shut down. Reduced motion: the ring stands still.
//!
//! Its agents or background commands working while the agent itself is idle: "2 agents
//! working", "Still running: Run the full test suite and 2 more", with the ring turning; the agent's being
//! idle is not said (the box shows it is ready). A turn held open only by its agents is shown the
//! same way, and a message goes straight in.
//! [`WorkRing`] is the one mark for working everywhere else (cards, the list, the top bar).

use dioxus::prelude::*;
use wire::{AgentKind, SessionState};

use super::AgentIcon;
use crate::model::{Row, SessionLog, ToolInfo, ToolLine, TurnState};
use agent_client_protocol_schema::v1::ToolKind;

fn file_name(p: &str) -> String {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_owned()
}

fn input_str(t: &ToolInfo, keys: &[&str]) -> Option<String> {
    let v = t.raw_input.as_ref()?;
    keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_str()).map(str::to_owned))
}

/// What a running tool call is doing, in a few words.
fn tool_label(t: &ToolInfo) -> String {
    let path = t.locations.first().map(|l| file_name(&l.0)).or_else(|| input_str(t, &["path", "file_path", "file"]).map(|p| file_name(&p)));
    match t.kind {
        ToolKind::Execute => format!("Running {}", input_str(t, &["command", "cmd"]).unwrap_or_else(|| t.title.clone())),
        ToolKind::Read => format!("Reading {}", path.unwrap_or_else(|| t.title.clone())),
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => format!("Writing {}", path.unwrap_or_else(|| t.title.clone())),
        ToolKind::Search => format!("Searching {}", input_str(t, &["pattern", "query"]).unwrap_or_default()).trim_end().to_owned(),
        ToolKind::Fetch => format!("Fetching {}", input_str(t, &["url"]).unwrap_or_default()).trim_end().to_owned(),
        ToolKind::Think => "Thinking".to_owned(),
        _ => match t.title.as_str() {
            "read_file" => format!("Reading {}", path.unwrap_or_default()).trim_end().to_owned(),
            "write_file" | "edit_file" => format!("Writing {}", path.unwrap_or_default()).trim_end().to_owned(),
            "" => "Working".to_owned(),
            other => other.replace('_', " "),
        },
    }
}

fn past(label: &str) -> String {
    for (now, then) in [("Reading", "Read"), ("Running", "Ran"), ("Writing", "Wrote"), ("Searching", "Searched"), ("Fetching", "Fetched")] {
        if let Some(rest) = label.strip_prefix(now) {
            return format!("{then}{rest}");
        }
    }
    label.to_owned()
}

/// What a log's agent is doing now, from its newest row.
fn doing(log: SessionLog) -> String {
    let rows = log.rows.read();
    for r in rows.iter().rev().take(6) {
        match &*r.read() {
            Row::Tool(t) if matches!(t.status, ToolLine::Pending | ToolLine::Running) && t.title != "delegate_task" => return tool_label(t),
            // Between steps, the step it just took ("Read run.py"): the model is thinking on it.
            Row::Tool(t) if matches!(t.status, ToolLine::Completed) && t.title != "delegate_task" => return past(&tool_label(t)),
            Row::Tool(_) | Row::Subagent(_) | Row::User { .. } => return "Thinking".to_owned(),
            Row::Thought { .. } => return "Thinking".to_owned(),
            Row::Agent { .. } => return "Writing".to_owned(),
            _ => {}
        }
    }
    "Thinking".to_owned()
}

/// "N agent(s)".
pub fn agents_word(n: usize) -> String {
    if n == 1 { "1 agent".to_owned() } else { format!("{n} agents") }
}

/// What works besides a chat's own reply: "2 agents", "1 command", "1 agent · 1 command".
pub fn things_word(agents: usize, commands: usize) -> String {
    let mut parts = Vec::new();
    if agents > 0 {
        parts.push(agents_word(agents));
    }
    if commands > 0 {
        parts.push(if commands == 1 { "1 command".to_owned() } else { format!("{commands} commands") });
    }
    parts.join(" · ")
}

/// Working, drawn the same everywhere: a small ring turning in `colour`, `size` px across.
/// Reduced motion: it stands still as a ring round a dot, unlike a done dot. Its colour is its
/// background (a mask cuts the ring), so it reads as the colour of what is working.
#[component]
pub fn WorkRing(colour: String, #[props(default = 8)] size: u32, #[props(default)] class: String) -> Element {
    rsx! {
        span { class: "work-ring {class}", style: "width: {size}px; height: {size}px; background: {colour}", "data-mark": "working", title: "working" }
    }
}

/// A background command in a few words: the description its agent gave the call (Claude's
/// Bash `description`), read off its card in the chat or in the sub-agent that runs it; else its title as the
/// host keeps it (the command line).
fn command_words(log: SessionLog, t: &wire::TaskEntry) -> String {
    let tc = t.tool_call_id.as_deref().unwrap_or(&t.id);
    let described = |l: SessionLog| {
        l.rows.read().iter().rev().find_map(|r| match &*r.read() {
            Row::Tool(x) if x.id == tc => Some(input_str(x, &["description"]).filter(|d| !d.trim().is_empty())),
            _ => None,
        }).flatten()
    };
    let child = || {
        let kids = log.children.read();
        kids.get(&t.owner).or_else(|| kids.get(wire::subagent_base(&t.owner))).copied()
    };
    let words = described(log).or_else(|| child().and_then(described)).unwrap_or_else(|| t.name.clone());
    format!("Still running: {}", words.trim())
}

/// The state shown: `None` when neither the agent nor any of its agents is busy. `(waiting on you,
/// label, since, only its agents or commands)`: `since` is when what is shown began, when the log can tell.
fn state_of(log: SessionLog) -> Option<(bool, String, Option<f64>, bool)> {
    let entry = log.entry.read();
    let turn = log.turn.read().clone();
    // A turn held open only by its background agents is idle here.
    let held = log.held_open();
    let busy = (matches!(turn, TurnState::Running | TurnState::Stopping) && !held) || matches!(entry.state, SessionState::Working | SessionState::WaitingOnYou);
    if entry.archived_at.is_some() || log.read_only.read().is_some() {
        return None;
    }
    if !busy {
        // Its own reply over, its agents or background commands still working. The
        // agent itself being idle is not said (the box shows it is ready); a command is
        // named by what it does, the newest first.
        let (n, m) = (entry.agents_working(), entry.commands_working());
        if n + m == 0 || entry.state == SessionState::Closed {
            return None;
        }
        let since = log.rows.read().iter().filter_map(|r| match &*r.read() {
            Row::Subagent(s) if s.state == "running" => Some(s.started_ms),
            _ => None,
        }).chain(entry.tasks.iter().filter(|t| t.running() && t.started_ms > 0.0).map(|t| t.started_ms)).reduce(f64::min);
        let newest = entry.tasks.iter().filter(|t| t.running()).max_by(|a, b| a.started_ms.total_cmp(&b.started_ms)).cloned();
        drop(entry);
        let label = match newest {
            Some(t) => {
                let mut l = command_words(log, &t);
                if m > 1 {
                    l.push_str(&format!(" and {} more", m - 1));
                }
                if n > 0 {
                    l.push_str(&format!(" · {} working", agents_word(n)));
                }
                l
            }
            None => format!("{} working", agents_word(n)),
        };
        return Some((false, label, since, true));
    }
    // A gate open in this chat: waiting on you.
    let rows = log.rows.read();
    for r in rows.iter().rev().take(30) {
        if let Row::Tool(t) = &*r.read() {
            if let Some(g) = &t.gate {
                let what = match g.category.as_str() {
                    "edit" => "approve the edit",
                    "command" => "approve the command",
                    _ => match t.kind {
                        ToolKind::Edit => "approve the edit",
                        ToolKind::Execute => "approve the command",
                        _ => "answer it",
                    },
                };
                return Some((true, format!("Waiting on you · {what}"), None, false));
            }
        }
    }
    if matches!(turn, TurnState::Stopping) {
        return Some((false, "Stopping…".to_owned(), None, false));
    }
    let running: Vec<(String, String)> = rows.iter().filter_map(|r| match &*r.read() {
        Row::Subagent(s) if s.state == "running" => Some((s.latest().0.to_string(), s.title.clone())),
        _ => None,
    }).collect();
    drop(rows);
    let label = match running.len() {
        0 => doing(log),
        1 => {
            let (sid, title) = &running[0];
            match log.children.read().get(sid).copied() {
                Some(c) => format!("{title} · {}", doing(c)),
                None => format!("{title} working"),
            }
        }
        n => format!("{n} sub-agents working"),
    };
    Some((false, label, None, false))
}

/// The chat on the box's top edge, at its left ("useful to have session name here …
/// just helping user identify what they are doing"): its mark (the chosen icon with its agent's badge,
/// else the agent's icon) and its name, always; what it is doing sits at the right end (`WorkingMark`).
#[component]
pub fn ChatLine(log: SessionLog) -> Element {
    let (name, icon, kind, agent) = {
        let e = log.entry.read();
        (e.shown_name(), e.icon.clone(), e.kind, e.agent.0.to_string())
    };
    rsx! {
        span { class: "chat-line pointer-events-auto min-w-[4.5rem] max-w-full h-6 inline-flex items-center gap-1.5 pl-1 pr-2.5 rounded-full border border-line2 bg-panel text-fg text-[11.5px] font-semibold z-10 shadow-[0_2px_8px_rgba(0,0,0,.35)]",
            title: "{name}",
            span { class: "shrink-0 flex", super::icon_picker::ChatMark { icon, kind, size: 16, agent } }
            span { class: "chat-line-name min-w-0 truncate", "{name}" }
        }
    }
}

#[component]
pub fn WorkingMark(log: SessionLog, pane: String, kind: AgentKind) -> Element {
    let shown = state_of(log);
    let since = shown.as_ref().and_then(|s| s.2);
    // The turn's clock: from the person's message, else from when this pane first saw it busy.
    let mut started = use_signal(|| None::<f64>);
    let mut now = use_signal(crate::model::now_ms);
    let busy = shown.is_some();
    use_effect(use_reactive!(|busy, since| {
        if let (true, Some(at)) = (busy, since) {
            if *started.peek() != Some(at) {
                started.set(Some(at));
            }
        } else if busy {
            if started.peek().is_none() {
                let rows = log.rows.peek();
                let at = rows.iter().enumerate().rev().find(|(_, r)| matches!(&*r.peek(), Row::User { .. })).and_then(|(i, _)| log.at_of(log.id_at(i)));
                started.set(Some(at.unwrap_or_else(crate::model::now_ms)));
            }
        } else if started.peek().is_some() {
            started.set(None);
        }
    }));
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(1000).await;
            if started.peek().is_some() {
                now.set(crate::model::now_ms());
            }
        }
    });
    let idle_agents = shown.as_ref().is_some_and(|s| s.3);
    let Some((waiting, label, _, _)) = shown else { return rsx! {} };
    let secs = started().map(|s| ((now() - s) / 1000.0).max(0.0) as i64).unwrap_or(0);
    let time = format!("{}:{:02}", secs / 60, secs % 60);
    let colour = super::branches::agent_colour(kind);
    let p = pane.clone();
    rsx! {
        button { class: if waiting { "working-mark pointer-events-auto ml-auto min-w-0 max-w-[60%] h-6 inline-flex items-center gap-1.5 pl-1 pr-2.5 rounded-full border border-yellow/60 bg-panel text-yellow text-[11.5px] cursor-pointer z-10 shadow-[0_2px_8px_rgba(0,0,0,.35)]" } else { "working-mark pointer-events-auto ml-auto min-w-0 max-w-[60%] h-6 inline-flex items-center gap-1.5 pl-1 pr-2.5 rounded-full border border-line2 bg-panel text-fg-dim text-[11.5px] cursor-default z-10 shadow-[0_2px_8px_rgba(0,0,0,.35)]" },
            "data-state": if waiting { "waiting" } else if idle_agents { "agents" } else { "working" },
            title: if waiting { "Waiting on you: go to the question" } else { "The agent is working" },
            onclick: move |_| if waiting {
                if let Some(g) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(&format!("[data-pane='{p}'] .gate")).ok().flatten()) {
                    g.scroll_into_view();
                }
            },
            span { class: "relative size-[18px] shrink-0 grid place-items-center",
                if waiting {
                    span { class: "absolute inset-0 rounded-full border-2 border-yellow" }
                } else {
                    svg { class: "working-spin absolute inset-0 animate-spin [animation-duration:1.4s] motion-reduce:animate-none", width: "18", height: "18", view_box: "0 0 18 18", fill: "none",
                        circle { cx: "9", cy: "9", r: "7.5", stroke: "{colour}", stroke_opacity: ".18", stroke_width: "1.6" }
                        path { d: "M9 1.5a7.5 7.5 0 0 1 7.5 7.5", stroke: "{colour}", stroke_width: "1.8", stroke_linecap: "round" }
                    }
                }
                span { class: "relative scale-[.72] flex", AgentIcon { kind, size: 14 } }
            }
            span { class: "working-label min-w-0 truncate", "{label}" }
            span { class: "working-time shrink-0 font-mono text-faint text-[11px]", "{time}" }
        }
    }
}
