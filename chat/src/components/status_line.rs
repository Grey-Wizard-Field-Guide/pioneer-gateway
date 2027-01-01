//! The status lines: each pane's own (its chat's agent and state, context, tokens and cost), and the
//! app's at the bottom of the window (sessions running, the protocol, the host).

use dioxus::prelude::*;
use wire::{SessionEntry, SessionState};

use super::AgentIcon;
use crate::model::LinkState;

/// 164000 → "164k", 61234 → "61.2k", 950 → "950".
pub fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=99_999 => {
            let s = format!("{:.1}k", n as f64 / 1000.0);
            s.replace(".0k", "k")
        }
        100_000..=999_999 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0).replace(".0M", "M"),
    }
}

/// One chat's line, at the bottom of its pane under the composer: the agent and its state, the
/// context meter, the tokens read and written over the chat, and the cost, as the agent reports
/// them. In a narrow pane the tokens go first, then the used / limit numbers; the meter and its
/// percent stay. Each figure says what it is in its tooltip.
#[component]
pub fn PaneStatus(
    entry: SessionEntry,
    /// The chat's log and the page's intents, for the check-in status and Request check-in.
    #[props(default)] log: Option<crate::model::SessionLog>,
    #[props(default)] on_intent: Option<EventHandler<crate::model::ChatIntent>>,
) -> Element {
    let e = entry;
    let agent = e.agent.0.rsplit('/').next().unwrap_or(&e.agent.0).to_owned();
    let (tone, state) = match e.state {
        SessionState::WaitingOnYou => ("text-yellow", "waiting on you"),
        SessionState::Working => ("text-blue", "working"),
        SessionState::Starting => ("text-blue", "starting"),
        SessionState::Done => ("text-green", "done"),
        SessionState::Closed => ("text-muted", "shut down"),
        SessionState::Idle => ("text-muted", "idle"),
    };
    let u = e.usage.clone().unwrap_or_default();
    let context = match (u.used, u.size) {
        (Some(used), Some(size)) if size > 0 => Some((used, size, (used as f64 * 100.0 / size as f64).round().min(100.0))),
        _ => None,
    };
    let tokens = (u.output_tokens + u.input_tokens + u.total_tokens > 0).then(|| {
        let read = u.input_read();
        let mut tip = if u.total_tokens > 0 {
            let mut t = format!("Input the model read over this chat's turns, cached or not: {read} tokens");
            if u.cached_read_tokens + u.cached_write_tokens > 0 {
                t += &format!(" ({} from the cache, {} written to it)", u.cached_read_tokens, u.cached_write_tokens);
            }
            t
        } else {
            "Input is counted from this chat's next turn".to_owned()
        };
        tip += &format!(".\nOutput the model wrote: {} tokens", u.output_tokens);
        if u.thought_tokens > 0 {
            tip += &format!(" ({} of them reasoning)", u.thought_tokens);
        }
        tip += ".\nAs the agent reports them at the end of each turn.";
        let words = if u.total_tokens > 0 { format!("{} in · {} out", short(read), short(u.output_tokens)) } else { format!("{} out", short(u.output_tokens)) };
        (words, tip)
    });
    // The agent's name stays whole on a wide pane (>= 720 px) while check-in words truncate instead.
    let cost = u.cost.map(|c| match u.currency.as_deref() {
        Some("USD") | None => format!("${c:.2}"),
        Some(other) => format!("{c:.2} {other}"),
    });
    let posture_chip = crate::agents::on(wire::devflags::SECURITY_POSTURES_PREVIEW)
        .then(|| e.runtime_posture.clone())
        .flatten()
        .map(|rp| {
            let accept_all = crate::perms::accepting_all(e.session_id.0.as_ref());
            let label = rp.effective.chip_label(accept_all);
            let is_unsandboxed = rp.effective.is_unsandboxed();
            let pending_restart = e.state != SessionState::Closed && rp.effective != rp.configured;
            let cls = if is_unsandboxed {
                "posture-chip shrink-0 inline-flex items-center gap-1 h-[18px] px-2 rounded-full border border-yellow/60 bg-yellow/10 text-yellow text-[10.5px] font-medium"
            } else {
                "posture-chip shrink-0 inline-flex items-center gap-1 h-[18px] px-2 rounded-full border border-green/50 bg-green/10 text-green text-[10.5px] font-medium"
            };
            (label, cls, is_unsandboxed, pending_restart)
        });
    rsx! {
        div { class: "pane-status h-[22px] shrink-0 flex items-center gap-3 px-3 @[640px]:px-5 text-muted text-[11px] whitespace-nowrap overflow-hidden",
            "data-session": "{e.session_id.0}",
            span { class: "pane-state flex items-center gap-1.5 min-w-0 @[720px]:min-w-fit {tone}",
                title: "This chat's agent and what it is doing",
                AgentIcon { kind: e.kind, size: 12 }
                span { class: "truncate", "{agent} · {state}" }
                // Its agents and background commands working while it is not.
                if e.state != SessionState::Working && e.others_working() {
                    span { class: "pane-agents text-blue shrink-0", "· {super::working_mark::things_word(e.agents_working(), e.commands_working())} working" }
                }
            }
            if let Some((label, cls, is_unsandboxed, pending_restart)) = posture_chip {
                span {
                    class: "{cls}",
                    "data-posture": if is_unsandboxed { "unsandboxed" } else { "protected" },
                    title: if is_unsandboxed { "Running without OS file protection (Gateway secret env scrub stays active)" } else { "OS file protection active for this chat" },
                    "{label}"
                }
                if pending_restart {
                    span {
                        class: "posture-restart-badge shrink-0 inline-flex items-center h-[18px] px-1.5 rounded-full border border-line2 bg-raised text-faint text-[10.5px]",
                        title: "Posture changed in Settings; applies once this chat restarts",
                        "Applies after restart"
                    }
                }
            }
            if let Some((used, size, pct)) = context {
                {
                    let fill = if pct >= 85.0 { "bg-red" } else if pct >= 65.0 { "bg-yellow" } else { "bg-blue" };
                    rsx! {
                        span { class: "context-meter flex items-center gap-1.5 shrink-0",
                            title: "Context: {used} of the model's {size} tokens in use, as the agent last reported",
                            span { class: "w-[56px] h-[4px] rounded-[3px] bg-line overflow-hidden",
                                span { class: "block h-full {fill}", style: "width: {pct}%" }
                            }
                            span { class: "context-pct", "{pct}%" }
                            span { class: "context-numbers hidden @[420px]:inline", "· {short(used)} / {short(size)}" }
                        }
                    }
                }
            }
            if let Some((words, tip)) = tokens {
                span { class: "tokens hidden @[560px]:inline shrink-0", title: "{tip}", "{words}" }
            }
            if let Some(c) = cost {
                span { class: "cost shrink-0", title: "Cost of this chat so far, as the agent reports it", "{c}" }
            }
            if !e.folder.path.is_empty() {
                CheckIn { folder: e.folder.path.clone(), folder_name: e.folder.name.clone(), session: e.session_id.clone(), live: e.state != SessionState::Closed && e.elsewhere.is_none(), log, on_intent }
            }
        }
    }
}

/// The chat's folder, checked in or not: changed files with lines, time since the last
/// commit, commits not pushed; amber past the folder's amber minutes, red past its red minutes.
/// Request check-in asks the agent to commit and push, queued while a turn runs.
#[component]
fn CheckIn(
    folder: String,
    folder_name: String,
    session: agent_client_protocol_schema::v1::SessionId,
    live: bool,
    log: Option<crate::model::SessionLog>,
    on_intent: Option<EventHandler<crate::model::ChatIntent>>,
) -> Element {
    let call = try_use_context::<super::widgets::GitCall>();
    let mut st = use_signal(|| None::<wire::GitStatus>);
    let mut requested = use_signal(|| false);
    {
        let folder = folder.clone();
        use_future(move || {
            let call = call.clone();
            let folder = folder.clone();
            async move {
                let Some(call) = call else { return };
                loop {
                    if let Ok(s) = super::widgets::ask::<wire::GitStatus>(&call, wire::GitRequest::Status { folder: folder.clone() }).await {
                        if st.peek().as_ref() != Some(&s) {
                            st.set(Some(s));
                        }
                    }
                    crate::clock::sleep_ms(10_000).await;
                }
            }
        });
    }
    let Some(s) = st() else { return rsx! {} };
    if !s.repo {
        return rsx! {};
    }
    let files: Vec<&wire::GitFile> = s.staged.iter().chain(s.changed.iter()).chain(s.untracked.iter()).collect();
    let mut paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    paths.dedup();
    // The full count (the lists are capped); a file both staged and changed counts once there too.
    let both = s.staged.iter().filter(|f| s.changed.iter().any(|c| c.path == f.path)).count() as u32;
    let n = ((s.n_staged + s.n_changed + s.n_untracked).saturating_sub(both) as usize).max(paths.len());
    let (added, removed) = files.iter().fold((0u32, 0u32), |(a, r), f| (a + f.added, r + f.removed));
    let now = crate::clock::now_secs();
    let since_min = s.last_commit_at.map(|t| (now - t).max(0) / 60);
    let since = s.last_commit_at.map(|t| crate::clock::ago(t, now)).unwrap_or_else(|| "no commit yet".into());
    let (tone, level) = match since_min {
        Some(m) if n > 0 && m >= s.red_min as i64 => ("text-red border-red/60 bg-red/10", "red"),
        Some(m) if n > 0 && m >= s.amber_min as i64 => ("text-yellow border-yellow/60 bg-yellow/10", "amber"),
        _ => ("text-faint border-line2", "plain"),
    };
    let mut tip = if n == 0 { format!("Everything in {folder_name} is committed.") } else { format!("Uncommitted in {folder_name}:") };
    for f in files.iter().take(30) {
        tip += &format!("\n{}  +{} −{}", f.path, f.added, f.removed);
    }
    if files.len() > 30 {
        tip += &format!("\n… and {} more", files.len() - 30);
    }
    tip += &format!("\nLast commit {since}");
    if s.unpushed > 0 {
        tip += &format!(" · {} not pushed{}", s.unpushed, s.upstream.as_ref().map(|u| format!(" to {u}")).unwrap_or_default());
    }
    tip += &format!("\nAmber after {} min, red after {} min (the folder's settings).", s.amber_min, s.red_min);
    let words = if n == 0 && s.unpushed == 0 {
        "checked in".to_owned()
    } else {
        let mut w = format!("{n} file{} · +{added} −{removed} · {since}", if n == 1 { "" } else { "s" });
        if s.unpushed > 0 {
            w += &format!(" · {} unpushed", s.unpushed);
        }
        w
    };
    let text = format!(
        "Please check in your work: commit the changes in {folder_name} with a clear message saying what changed{}.",
        match (&s.upstream, &s.branch) {
            (Some(_), Some(b)) => format!(", then push {b} to origin"),
            _ => String::new(),
        }
    );
    let can = live && on_intent.is_some() && (n > 0 || s.unpushed > 0);
    rsx! {
        span { class: "check-in ml-auto min-w-0 shrink inline-flex items-center gap-1.5 h-[18px] px-2 rounded-full border text-[11px] whitespace-nowrap {tone}",
            "data-level": "{level}", "data-files": "{n}", title: "{tip}",
            span { class: "size-[6px] shrink-0 rounded-full bg-current" }
            span { class: "check-in-words hidden @[560px]:inline min-w-0 truncate", "{words}" }
        }
        if requested() {
            span { class: "check-in-requested shrink-0 text-green text-[11px]", "✓ Requested" }
        } else if can {
            button { class: "request-checkin shrink-0 h-[18px] px-2 rounded-md border border-line2 text-fg-dim text-[11px] cursor-pointer hover:text-fg hover:border-blue",
                title: "Ask the agent to commit (and push) its work: sent now, or queued while a turn runs",
                onclick: move |_| {
                    // A turn held open only by its agents takes it now.
                    let running = log.is_some_and(|l| matches!(*l.turn.peek(), crate::model::TurnState::Running | crate::model::TurnState::Stopping) && !*l.held.peek());
                    if let Some(h) = on_intent {
                        h.call(if running {
                            crate::model::ChatIntent::Queue { session_id: session.clone(), text: text.clone(), blocks: vec![] }
                        } else {
                            crate::model::ChatIntent::Prompt { session_id: session.clone(), text: text.clone() }
                        });
                    }
                    requested.set(true);
                    spawn(async move {
                        crate::clock::sleep_ms(3000).await;
                        requested.set(false);
                    });
                },
                "Request check-in"
            }
        }
    }
}

/// The window's own facts, in the top bar: how many chats wait on you or are working (a
/// click opens Open…, those chats first), and the host's dot (its tooltip says which host). The
/// bottom status line is gone: a pane's own status is in the pane.
/// The top bar's count: chats mid-reply and agents working, named apart; empty when none.
pub fn working_words(chats: usize, agents: usize, commands: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    if chats > 0 {
        parts.push(if chats == 1 { "1 chat working".to_owned() } else { format!("{chats} chats working") });
    }
    if agents + commands > 0 {
        parts.push(format!("{} working", super::working_mark::things_word(agents, commands)));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_top_bar_names_chats_and_agents_apart() {
        assert_eq!(super::working_words(0, 2, 0), "2 agents working");
        assert_eq!(super::working_words(1, 2, 0), "1 chat working · 2 agents working");
        assert_eq!(super::working_words(2, 1, 0), "2 chats working · 1 agent working");
        assert_eq!(super::working_words(1, 0, 0), "1 chat working");
        assert_eq!(super::working_words(0, 0, 0), "");
        // Background commands count with the agents.
        assert_eq!(super::working_words(0, 0, 1), "1 command working");
        assert_eq!(super::working_words(0, 1, 1), "1 agent · 1 command working");
        assert_eq!(super::working_words(1, 0, 2), "1 chat working · 2 commands working");
    }
}

/// The window's own facts, in the top bar (agents working and pending approvals with hover preview).
#[component]
pub fn TopStatus(
    link: LinkState,
    waiting: usize,
    running: usize,
    #[props(default)] agents: usize,
    #[props(default)] commands: usize,
    #[props(default)] two_strip: bool,
    #[props(default)] ws: Option<Signal<wire::Workspace>>,
    #[props(default)] sessions: Option<ReadSignal<wire::Sessions>>,
    #[props(default)] on_intent: Option<EventHandler<crate::model::ChatIntent>>,
    on_open: EventHandler<()>,
) -> Element {
    let mut hovered = use_signal(|| false);
    let mut leave_gen = use_hook(|| CopyValue::new(0u64));
    let shared_clock = try_use_context::<super::approval_tray::ApprovalClockCtx>().map(|c| c.0);
    let mut local_clock_now = use_signal(|| crate::model::now_ms().max(0.0) as u64);
    let mut tick_gen = use_hook(|| CopyValue::new(0u64));
    let mut tick_active = use_hook(|| CopyValue::new(false));

    let gates_sig = try_use_context::<super::approval_tray::TrayGatesCtx>().map(|c| c.0);
    let scrolled_sig = try_use_context::<super::approval_tray::ScrolledUpPanesCtx>().map(|c| c.0);
    let pending_items: Vec<super::approval_tray::TrayCardItem> = match (gates_sig, ws, sessions) {
        (Some(g), Some(w), Some(s)) => {
            let g_read = g.read();
            let w_read = w.read();
            let s_read = s.read();
            let empty_scrolled = std::collections::HashSet::new();
            let scrolled_guard = scrolled_sig.as_ref().map(|sc| sc.read());
            let scrolled_ref = scrolled_guard.as_deref().unwrap_or(&empty_scrolled);
            super::approval_tray::build_all_pending_items(&g_read, &w_read, &s_read, scrolled_ref)
        }
        _ => Vec::new(),
    };
    let pending_total = pending_items.len();

    // Auto-close popover when approvals drain; share `ApprovalClockCtx` when mounted inside `ChatPage`,
    // falling back to a local generation-guarded 1s ticker only when mounted standalone.
    use_effect(move || {
        let has_gates = gates_sig.is_some_and(|g| !g.read().is_empty());
        if !has_gates {
            if *hovered.peek() {
                hovered.set(false);
            }
            if *tick_active.peek() {
                tick_active.set(false);
                let next = tick_gen.peek().wrapping_add(1);
                tick_gen.set(next);
            }
            return;
        }
        if shared_clock.is_some() {
            return;
        }
        if !*tick_active.peek() {
            tick_active.set(true);
            let gen_id = tick_gen.peek().wrapping_add(1);
            tick_gen.set(gen_id);
            local_clock_now.set(crate::model::now_ms().max(0.0) as u64);
            spawn(async move {
                loop {
                    crate::clock::sleep_ms(1000).await;
                    if !*tick_active.peek() || *tick_gen.peek() != gen_id {
                        break;
                    }
                    local_clock_now.set(crate::model::now_ms().max(0.0) as u64);
                }
            });
        }
    });

    let on_enter = move |_| {
        let next = leave_gen.peek().wrapping_add(1);
        leave_gen.set(next);
        if !*hovered.peek() {
            if shared_clock.is_none() {
                local_clock_now.set(crate::model::now_ms().max(0.0) as u64);
            }
            hovered.set(true);
        }
    };
    let on_leave = move |_| {
        let seq = leave_gen.peek().wrapping_add(1);
        leave_gen.set(seq);
        spawn(async move {
            crate::clock::sleep_ms(180).await;
            if *leave_gen.peek() == seq {
                hovered.set(false);
            }
        });
    };

    let show_popover = hovered() && pending_total > 0 && ws.is_some() && on_intent.is_some();
    let pop_open_ctx = try_use_context::<super::approval_tray::WaitingPopoverOpenCtx>();
    use_effect(move || {
        let open = hovered() && gates_sig.is_some_and(|g| !g.read().is_empty());
        if let Some(mut ctx) = pop_open_ctx {
            if *ctx.0.peek() != open {
                ctx.0.set(open);
            }
        }
    });
    use_drop(move || {
        tick_active.set(false);
        let next = tick_gen.peek().wrapping_add(1);
        tick_gen.set(next);
        if let Some(mut ctx) = pop_open_ctx {
            if *ctx.0.peek() {
                ctx.0.set(false);
            }
        }
    });
    let now = shared_clock.map(|c| c()).unwrap_or_else(|| local_clock_now());
    let popover = if show_popover {
        if let (Some(ws_sig), Some(intent_cb)) = (ws, on_intent) {
            rsx! {
                div { class: "waiting-popover-bridge absolute right-0 top-full pt-2 z-[45]",
                    div {
                        class: "waiting-popover w-[404px] max-w-[calc(100vw-24px)] max-h-[70vh] overflow-y-auto rounded-[11px] border border-line2 bg-panel p-2 shadow-[0_16px_40px_rgba(0,0,0,.72)] flex flex-col gap-2",
                        role: "region",
                        "aria-label": "Pending approvals",
                        "data-count": "{pending_total}",
                        div { class: "flex items-center justify-between px-1 text-[11.5px] text-fg-dim",
                            span {
                                strong { class: "text-fg-strong font-semibold",
                                    if pending_total == 1 { "1 approval waiting" } else { "{pending_total} approvals waiting" }
                                }
                                " · act here or jump to chat"
                            }
                        }
                        for item in pending_items {
                            super::approval_tray::ApprovalActionCard {
                                key: "{item.gate.session_id.0}-{item.gate.tool_call_id}",
                                item,
                                now,
                                ws: ws_sig,
                                on_intent: intent_cb,
                                in_popover: true,
                                on_jumped: move |_| hovered.set(false),
                            }
                        }
                    }
                }
            }
        } else {
            rsx! {}
        }
    } else {
        rsx! {}
    };

    let (dot, state, words) = match &link {
        LinkState::Connecting => ("bg-yellow", "connecting", "connecting to the host".to_owned()),
        LinkState::Open { address } => ("bg-green", "open", format!("host {address} · ACP v1")),
        LinkState::Closed { reason } => ("bg-red", "closed", format!("host disconnected: {reason}")),
    };
    // Chats mid-reply and agents working, named apart: an agent can work on after its
    // chat's reply has ended.
    let working = working_words(running, agents, commands);
    let busy_title = if pending_total > 0 {
        "Hover to review and approve · click to open switcher"
    } else {
        "Chats waiting on you or working, and agents working: open them"
    };
    if two_strip {
        let idle = waiting == 0 && working.is_empty();
        let pill_border = if waiting > 0 { "border-yellow/50" } else { "border-line2" };
        let open_chats = sessions.map(|s| {
            s.read()
                .sessions
                .iter()
                .filter(|e| !crate::safeshare::absent_entry(e) && e.archived_at.is_none() && e.state != SessionState::Closed)
                .count()
        }).unwrap_or(0);
        return rsx! {
            if idle {
                span { class: "busy-count sr-only",
                    "data-waiting": "{waiting}", "data-running": "{running}", "data-agents": "{agents}", "data-commands": "{commands}",
                }
            } else {
                div {
                    class: "busy-count-wrap relative shrink-0",
                    onmouseenter: on_enter,
                    onmouseleave: on_leave,
                    button { class: "busy-count h-[26px] shrink-0 inline-flex items-center gap-2 px-2.5 rounded-[7px] border {pill_border} bg-bg text-[12px] cursor-pointer hover:border-blue/60",
                        title: "{busy_title}",
                        "data-waiting": "{waiting}", "data-running": "{running}", "data-agents": "{agents}", "data-commands": "{commands}",
                        onclick: move |_| {
                            hovered.set(false);
                            on_open.call(());
                        },
                        if waiting > 0 {
                            span { class: "inline-flex items-center gap-1.5 text-fg font-medium", span { class: "size-[7px] rounded-full bg-yellow" } "{waiting} waiting" }
                        }
                        if waiting > 0 && !working.is_empty() {
                            span { class: "text-faint", "·" }
                        }
                        if !working.is_empty() {
                            span { class: "inline-flex items-center gap-1.5 text-blue", super::WorkRing { colour: "var(--color-blue)", size: 9 } "{working}" }
                        }
                    }
                    {popover}
                }
            }
            SystemHealthChip {
                link,
                waiting,
                running,
                agents,
                commands,
                open_chats,
                on_intent,
            }
        };
    }
    rsx! {
        div {
            class: "busy-count-wrap relative shrink-0",
            onmouseenter: on_enter,
            onmouseleave: on_leave,
            button { class: "busy-count h-7 shrink-0 inline-flex items-center gap-2.5 px-2.5 rounded-[7px] border border-line2 bg-bg text-[12px] cursor-pointer hover:border-blue/60",
                title: "{busy_title}",
                "data-waiting": "{waiting}", "data-running": "{running}", "data-agents": "{agents}", "data-commands": "{commands}",
                onclick: move |_| {
                    hovered.set(false);
                    on_open.call(());
                },
                if waiting == 0 && working.is_empty() {
                    span { class: "text-faint", "nothing running" }
                } else {
                    if waiting > 0 {
                        span { class: "inline-flex items-center gap-1.5 text-fg-dim", span { class: "size-[7px] rounded-full bg-yellow" } "{waiting} waiting" }
                    }
                    if !working.is_empty() {
                        span { class: "inline-flex items-center gap-1.5 text-fg-dim", super::WorkRing { colour: "var(--color-blue)", size: 9 } "{working}" }
                    }
                }
            }
            {popover}
        }
        span { class: "host-dot shrink-0 size-[9px] rounded-full {dot}", "data-link": "{state}", title: "{words}", "aria-label": "{words}" }
    }
}

/// Privacy mode toggle in the top bar: off, a quiet eye; on, the purple "Privacy mode" badge.
/// Its menu holds the window's switch and a way to Settings › Privacy mode.
/// `Alt H` turns the window on; only a click here turns it off.
#[component]
pub fn SafeShareSwitch(
    #[props(default)] two_strip: bool,
    #[props(default)] sessions: Option<ReadSignal<wire::Sessions>>,
    on_settings: EventHandler<()>,
) -> Element {
    let on = crate::safeshare::on();
    let mut menu = use_signal(|| false);
    let hidden_pending = on
        && crate::agents::on(wire::devflags::PROJECT_FIRST_WORKSPACES)
        && match (try_use_context::<super::approval_tray::TrayGatesCtx>(), sessions) {
            (Some(gates_ctx), Some(s_sig)) => {
                super::approval_tray::has_hidden_pending_approval(&gates_ctx.0.read(), &s_sig.read())
            }
            _ => false,
        };
    let badge_h = if two_strip { "h-[26px]" } else { "h-7" };
    let eye_cls = if two_strip {
        "safe-share-eye h-[26px] w-[26px] grid place-items-center rounded-[7px] border border-line2 bg-bg text-muted cursor-pointer hover:text-fg hover:bg-raised"
    } else {
        "safe-share-eye h-7 inline-flex items-center px-1.5 rounded-[7px] text-muted cursor-pointer hover:text-fg hover:bg-raised"
    };
    rsx! {
        div { class: "relative shrink-0",
            if on {
                button { class: "safe-share-badge {badge_h} inline-flex items-center gap-1.5 px-2.5 rounded-[7px] border border-purple/60 bg-purple/15 text-purple text-[12px] font-semibold cursor-pointer hover:bg-purple/25",
                    "data-safe-share": "on", title: "Privacy mode is on in this window: click to turn it off",
                    onclick: move |_| menu.toggle(),
                    span { class: "relative inline-flex",
                        EyeGlyph { off: true }
                        if hidden_pending {
                            span { class: "safe-share-hidden-dot absolute -top-0.5 -right-0.5 size-[6px] rounded-full bg-amber", "aria-hidden": "true" }
                        }
                    }
                    span { "Privacy mode" }
                }
            } else {
                button { class: "{eye_cls}",
                    "data-safe-share": "off", title: "Privacy mode for this window (Alt H)",
                    onclick: move |_| menu.toggle(),
                    EyeGlyph { off: false }
                }
            }
            if menu() {
                div { class: "fixed inset-0 z-30", onclick: move |_| menu.set(false) }
                div { class: "safe-share-menu absolute right-0 top-[34px] z-40 w-[270px] rounded-[10px] border border-line2 bg-panel p-1.5 shadow-xl text-[12.5px]",
                    button { class: "safe-share-toggle w-full flex items-center gap-2.5 px-2.5 py-2 rounded-[7px] text-fg text-left cursor-pointer hover:bg-raised",
                        "data-on": if on { "yes" } else { "no" },
                        onclick: move |_| { menu.set(false); crate::safeshare::set_on(!on); },
                        span { class: if on { "relative w-[30px] h-[17px] rounded-full bg-purple shrink-0" } else { "relative w-[30px] h-[17px] rounded-full bg-line2 shrink-0" },
                            span { class: if on { "absolute top-[2px] left-[15px] size-[13px] rounded-full bg-fg-strong" } else { "absolute top-[2px] left-[2px] size-[13px] rounded-full bg-fg-dim" } }
                        }
                        span { class: "flex-1", "Privacy mode for this window" }
                        if !on { span { class: "kbd", "Alt H" } }
                    }
                    div { class: "px-2.5 pb-1.5 text-faint text-[11.5px] leading-snug",
                        if on { "On: this window hides your private names and private projects. Your other windows show everything." } else { "Masks sensitive names and hides private projects in this window when sharing your screen." }
                    }
                    div { class: "my-1 h-px bg-line" }
                    button { class: "safe-share-settings w-full px-2.5 py-1.5 rounded-[7px] text-fg-dim text-left cursor-pointer hover:bg-raised hover:text-fg",
                        onclick: move |_| { menu.set(false); on_settings.call(()); },
                        "Privacy mode settings…"
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HealthSummary {
    level: &'static str,
    dot_cls: &'static str,
    badge_cls: &'static str,
    badge_label: &'static str,
    link_state: &'static str,
    gateway_label: String,
    gateway_detail: String,
    memory_label: String,
    memory_tone: &'static str,
    memory_detail: String,
    memory_reason: Option<String>,
    memory_issues: Vec<wire::MemoryHealthIssue>,
    memory_sync: Option<String>,
    memory_sweep: Option<String>,
    tooltip: String,
}

fn truncate_reason(raw: &str, max_chars: usize) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        single_line
    } else {
        let mut s: String = single_line.chars().take(max_chars.saturating_sub(1)).collect();
        while s.ends_with(' ') {
            s.pop();
        }
        s.push('…');
        s
    }
}

fn short_clock_hm(ts: &str) -> String {
    crate::clock::local_hhmm(ts)
}

fn health_summary(link: &LinkState, mem: Option<&wire::MemoryInfo>, mem_setting: bool) -> HealthSummary {
    let (link_state, gw_label, gw_detail) = match link {
        LinkState::Open { address } => ("open", "Connected".to_owned(), address.clone()),
        LinkState::Connecting => ("connecting", "Reconnecting…".to_owned(), "Trying to reach Gateway".to_owned()),
        LinkState::Closed { reason } => ("closed", "Disconnected".to_owned(), reason.clone()),
    };

    let (
        mem_label,
        mem_tone,
        mem_detail,
        mem_reason,
        mem_issues,
        mem_sync,
        mem_sweep,
        mem_short,
        mem_error,
        mem_checking,
        mem_warn,
    ) = match mem {
        None => (
            "Unavailable".to_owned(),
            "text-faint",
            "Waiting for Gateway status".to_owned(),
            None,
            Vec::new(),
            None,
            None,
            "Memory status loading".to_owned(),
            false,
            false,
            false,
        ),
        Some(m) => {
            let configured = m.address.is_some();
            let capturing = m.launch_on && mem_setting && configured && m.why_not.is_none();
            let behind = m.caught_up.as_ref().map(|c| c.behind.len()).unwrap_or(0);
            let caught_err = m.caught_up.as_ref().and_then(|c| c.error.as_deref());
            let pending = m.pending.len();
            let sweep_warn = m.sweep.as_ref().is_some_and(|w| !w.ok || !w.warning.is_empty());
            // Local capture warnings (actual errors, retries, sweep warnings, or configured store
            // unable to capture — never normal background sync `behind > 0`).
            let capture_warn = caught_err.is_some()
                || pending > 0
                || sweep_warn
                || (configured && m.why_not.is_some());

            // Memory Service processing health from `GET {store}/health` (fail-closed: never green
            // when service_health reports error/unreachable/warning/checking or while initial probe
            // has not arrived yet for a configured store).
            let (svc_error, svc_unreachable, svc_checking, svc_warn, svc_issues) = if !configured {
                (false, false, false, false, Vec::new())
            } else {
                match m.service_health.as_ref() {
                    None => (false, false, true, true, Vec::new()),
                    Some(sh) => {
                        let any_err_issue = sh
                            .issues
                            .iter()
                            .any(|i| i.severity == wire::MemoryIssueSeverity::Error);
                        let is_unreachable = sh.status == wire::MemoryHealthStatus::Unreachable;
                        let is_checking = sh.status == wire::MemoryHealthStatus::Checking;
                        let is_error = is_unreachable
                            || sh.status == wire::MemoryHealthStatus::Error
                            || any_err_issue
                            || (!sh.ok && sh.status == wire::MemoryHealthStatus::Ok);
                        let is_warn = is_error
                            || is_checking
                            || sh.status == wire::MemoryHealthStatus::Warning
                            || !sh.ok
                            || !sh.issues.is_empty();
                        (is_error, is_unreachable, is_checking, is_warn, sh.issues.clone())
                    }
                }
            };

            let warn = capture_warn || svc_warn;

            // Hard UI invariant: active Memory service error surfaces red even if local capture is paused.
            let (label, tone) = if svc_error {
                ("Needs attention".to_owned(), "text-red")
            } else if svc_checking && !capture_warn {
                ("Checking…".to_owned(), "text-yellow")
            } else if svc_warn {
                ("Warning".to_owned(), "text-yellow")
            } else if capturing && !capture_warn {
                ("Healthy".to_owned(), "text-green")
            } else if capturing && capture_warn {
                ("Attention".to_owned(), "text-yellow")
            } else if !mem_setting {
                ("Paused".to_owned(), "text-yellow")
            } else if !configured {
                ("Not configured".to_owned(), "text-faint")
            } else {
                ("Off".to_owned(), "text-yellow")
            };

            let detail = if let Some(addr) = m.address.as_deref() {
                addr.to_owned()
            } else {
                m.why_not
                    .clone()
                    .filter(|w| !w.contains("env file"))
                    .unwrap_or_else(|| "No Datalake configured".to_owned())
            };

            let reason = if capture_warn {
                let text = if pending > 0 {
                    match m.pending.iter().map(|p| p.error.trim()).find(|e| !e.is_empty()) {
                        Some(err) => format!("Retry failed: {}", truncate_reason(err, 96)),
                        None => "Waiting to retry a failed upload".to_owned(),
                    }
                } else if let Some(err) = caught_err.map(str::trim).filter(|e| !e.is_empty()) {
                    format!("Sync check failed: {}", truncate_reason(err, 92))
                } else if let Some(w) = m.sweep.as_ref().filter(|w| !w.ok || !w.warning.is_empty()) {
                    let msg = w.warning.trim();
                    if !msg.is_empty() {
                        if !w.ok {
                            format!("Sweep failed: {}", truncate_reason(msg, 96))
                        } else {
                            truncate_reason(msg, 110)
                        }
                    } else {
                        "Last capture sweep failed to reach the store".to_owned()
                    }
                } else if let Some(why) = m.why_not.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                    truncate_reason(why, 110)
                } else {
                    "Memory capture needs attention".to_owned()
                };
                Some(text)
            } else if svc_checking {
                Some("Checking Memory service health…".to_owned())
            } else {
                None
            };

            let sync = if caught_err.is_some() {
                None
            } else if let Some(c) = &m.caught_up {
                if behind == 0 {
                    Some(format!("{} / {} caught up", c.caught_up, c.pieces))
                } else {
                    Some(format!("{} / {} caught up · {} behind", c.caught_up, c.pieces, behind))
                }
            } else if pending > 0 {
                Some(format!("{pending} waiting to retry"))
            } else if capturing {
                Some("Caught up".to_owned())
            } else {
                None
            };

            let sync = if pending > 0 && m.caught_up.is_some() && caught_err.is_none() {
                sync.map(|s| format!("{s} · {pending} waiting to retry"))
            } else {
                sync
            };

            // Rename upload sweep copy so capture sweeps are never mistaken for Memory processing health.
            let sweep = m.sweep.as_ref().map(|w| {
                let at = short_clock_hm(&w.at);
                if !w.ok {
                    format!("Capture sweep failed ({at})")
                } else if !w.warning.is_empty() {
                    format!("Capture sweep warning ({at})")
                } else {
                    format!("Capture sweep ok ({at})")
                }
            });

            // Tooltip short text must never say "Memory caught up" while Memory has any error/warning/checking state.
            let short = if svc_unreachable {
                "Memory service unreachable".to_owned()
            } else if svc_error {
                "Memory needs attention".to_owned()
            } else if svc_checking && !capture_warn {
                "Checking memory health…".to_owned()
            } else if svc_warn {
                if svc_issues.len() == 1 {
                    "1 memory warning".to_owned()
                } else if svc_issues.len() > 1 {
                    format!("{} memory warnings", svc_issues.len())
                } else {
                    "Memory warning".to_owned()
                }
            } else if caught_err.is_some() {
                "Memory check failed".to_owned()
            } else if pending > 0 {
                format!("Memory {pending} waiting to retry")
            } else if sweep_warn {
                "Memory sweep warning".to_owned()
            } else if configured && m.why_not.is_some() {
                "Memory not capturing".to_owned()
            } else if behind > 0 {
                format!("Memory syncing ({behind} behind)")
            } else if capturing {
                "Memory caught up".to_owned()
            } else if !mem_setting {
                "Memory paused".to_owned()
            } else {
                "Memory not configured".to_owned()
            };

            (
                label,
                tone,
                detail,
                reason,
                svc_issues,
                sync,
                sweep,
                short,
                svc_error,
                svc_checking && !capture_warn,
                warn,
            )
        }
    };

    let (level, dot_cls, badge_cls, badge_label) = match link {
        LinkState::Closed { .. } => ("error", "bg-red", "text-red bg-red/10 border-red/40", "Disconnected"),
        LinkState::Connecting => ("warn", "bg-yellow", "text-yellow bg-yellow/10 border-yellow/40", "Reconnecting"),
        LinkState::Open { .. } if mem_error => ("error", "bg-red", "text-red bg-red/10 border-red/40", "Error"),
        LinkState::Open { .. } if mem_checking => ("warn", "bg-yellow", "text-yellow bg-yellow/10 border-yellow/40", "Checking"),
        LinkState::Open { .. } if mem_warn => ("warn", "bg-yellow", "text-yellow bg-yellow/10 border-yellow/40", "Attention"),
        LinkState::Open { .. } => ("ok", "bg-green", "text-green bg-green/10 border-green/40", "Healthy"),
    };

    let tooltip = match link {
        LinkState::Open { address } => format!("Connected · {mem_short} · host {address} · ACP v1"),
        LinkState::Connecting => "Reconnecting to Gateway…".to_owned(),
        LinkState::Closed { reason } => format!("Disconnected · {reason}"),
    };

    HealthSummary {
        level,
        dot_cls,
        badge_cls,
        badge_label,
        link_state,
        gateway_label: gw_label,
        gateway_detail: gw_detail,
        memory_label: mem_label,
        memory_tone: mem_tone,
        memory_detail: mem_detail,
        memory_reason: mem_reason,
        memory_issues: mem_issues,
        memory_sync: mem_sync,
        memory_sweep: mem_sweep,
        tooltip,
    }
}

/// Clickable System Health status chip & popover in the two-strip top bar.
/// Uses a non-blocking window click-outside + Escape listener so outside clicks dismiss cleanly
/// without swallowing the target click.
#[component]
fn SystemHealthChip(
    link: LinkState,
    waiting: usize,
    running: usize,
    agents: usize,
    commands: usize,
    open_chats: usize,
    on_intent: Option<EventHandler<crate::model::ChatIntent>>,
) -> Element {
    let mut open = use_signal(|| false);
    let prefs = try_use_context::<crate::prefs::PrefsCtx>();
    let summary = match prefs {
        Some(p) => {
            let st = p.state.read();
            health_summary(&link, Some(&st.about.memory), st.settings.switches.memory)
        }
        None => health_summary(&link, None, true),
    };

    #[cfg(target_arch = "wasm32")]
    use_effect(move || {
        use wasm_bindgen::{JsCast, closure::Closure};
        if !open() {
            return;
        }
        let Some(win) = web_sys::window() else { return };
        let on_down = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
            let inside = ev
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| el.closest(".health-popover-wrap").ok().flatten())
                .is_some();
            if !inside {
                open.set(false);
            }
        });
        let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
            if ev.key() == "Escape" {
                open.set(false);
            }
        });
        let _ = win.add_event_listener_with_callback_and_bool("mousedown", on_down.as_ref().unchecked_ref(), true);
        let _ = win.add_event_listener_with_callback_and_bool("keydown", on_key.as_ref().unchecked_ref(), true);
        let down_fn = on_down.into_js_value();
        let key_fn = on_key.into_js_value();
        spawn(async move {
            loop {
                crate::clock::sleep_ms(120).await;
                if !*open.peek() {
                    break;
                }
            }
            if let Some(w) = web_sys::window() {
                let _ = w.remove_event_listener_with_callback_and_bool("mousedown", down_fn.unchecked_ref(), true);
                let _ = w.remove_event_listener_with_callback_and_bool("keydown", key_fn.unchecked_ref(), true);
            }
        });
    });

    let active_summary = {
        let mut parts: Vec<String> = Vec::new();
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        let work = working_words(running, agents, commands);
        if !work.is_empty() {
            parts.push(work);
        }
        if parts.is_empty() {
            if open_chats == 0 {
                "Idle · no open chats".to_owned()
            } else if open_chats == 1 {
                "Idle · 1 open chat".to_owned()
            } else {
                format!("Idle · {open_chats} open chats")
            }
        } else {
            parts.join(" · ")
        }
    };

    let dot_cls = summary.dot_cls;
    let link_state = summary.link_state;
    let tip = summary.tooltip.clone();
    let health_level = summary.level;
    rsx! {
        div { class: "health-popover-wrap relative shrink-0",
            button {
                r#type: "button",
                class: "host-status-chip health-status-btn h-[26px] w-[26px] shrink-0 grid place-items-center rounded-[7px] border border-line2 bg-bg cursor-pointer hover:bg-raised hover:border-blue/60",
                "data-health": "{health_level}",
                "aria-expanded": if open() { "true" } else { "false" },
                "aria-label": "{tip}",
                title: "{tip}",
                onclick: move |_| open.toggle(),
                span {
                    class: "host-dot shrink-0 size-[8px] rounded-full {dot_cls}",
                    "data-link": "{link_state}",
                    title: "{tip}",
                    "aria-label": "{tip}",
                }
            }
            if open() {
                div {
                    class: "health-popover absolute right-0 top-[34px] z-40 w-[300px] max-w-[calc(100vw-24px)] rounded-[10px] border border-line2 bg-panel p-2.5 shadow-xl text-[12px] flex flex-col gap-2.5",
                    role: "dialog",
                    "aria-label": "System health",
                    "data-health": "{health_level}",
                    div { class: "flex items-center justify-between gap-2 px-1",
                        span { class: "text-fg-strong font-semibold text-[12.5px]", "System health" }
                        span { class: "px-2 py-0.5 rounded-full border text-[11px] font-medium leading-tight {summary.badge_cls}", "{summary.badge_label}" }
                    }
                    div { class: "h-px bg-line" }
                    // Gateway
                    div { class: "health-section flex flex-col gap-0.5 px-1", "data-section": "gateway",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-faint text-[11px] uppercase tracking-wider font-medium", "Gateway" }
                            span { class: "text-fg font-medium", "{summary.gateway_label}" }
                        }
                        div { class: "text-fg-dim text-[11.5px] font-mono truncate", title: "{summary.gateway_detail}", "{summary.gateway_detail}" }
                    }
                    div { class: "h-px bg-line/70" }
                    // Memory
                    div { class: "health-section flex flex-col gap-1 px-1", "data-section": "memory",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-faint text-[11px] uppercase tracking-wider font-medium", "Memory" }
                            span { class: "font-medium {summary.memory_tone}", "{summary.memory_label}" }
                        }
                        div { class: "text-fg-dim text-[11.5px] break-words", "{summary.memory_detail}" }
                        if !summary.memory_issues.is_empty() {
                            div { class: "health-memory-issues flex flex-col gap-1.5 my-0.5",
                                for issue in summary.memory_issues.iter().take(3) {
                                    {
                                        let is_err = issue.severity == wire::MemoryIssueSeverity::Error;
                                        let box_cls = if is_err {
                                            "health-issue-card flex items-start gap-2 rounded-[7px] border border-red/35 bg-red/10 px-2 py-1.5 text-[11px] leading-snug text-fg"
                                        } else {
                                            "health-issue-card flex items-start gap-2 rounded-[7px] border border-yellow/35 bg-yellow/10 px-2 py-1.5 text-[11px] leading-snug text-fg"
                                        };
                                        let dot = if is_err { "bg-red" } else { "bg-yellow" };
                                        rsx! {
                                            div {
                                                key: "{issue.code}",
                                                class: "{box_cls}",
                                                "data-issue-code": "{issue.code}",
                                                span { class: "mt-[4px] size-[6px] shrink-0 rounded-full {dot}", "aria-hidden": "true" }
                                                span { class: "min-w-0 break-words", "{crate::safeshare::m(&issue.summary)}" }
                                            }
                                        }
                                    }
                                }
                                if summary.memory_issues.len() > 3 {
                                    div { class: "text-faint text-[11px]", "+{summary.memory_issues.len() - 3} more in Memory settings" }
                                }
                            }
                        }
                        if let Some(reason) = summary.memory_reason.as_deref() {
                            div {
                                class: "health-memory-reason text-yellow text-[11px] truncate",
                                title: "{reason}",
                                "{reason}"
                            }
                        }
                        if let Some(sync) = summary.memory_sync.as_deref() {
                            div { class: "text-faint text-[11px]", "{sync}" }
                        }
                        if let Some(sweep) = summary.memory_sweep.as_deref() {
                            div { class: "text-faint text-[11px]", "{sweep}" }
                        }
                        if let Some(intent_cb) = on_intent {
                            button {
                                r#type: "button",
                                class: "health-memory-settings mt-0.5 w-full flex items-center justify-between px-2 py-1 rounded-[6px] text-blue text-[11.5px] font-medium text-left cursor-pointer hover:bg-raised",
                                onclick: move |_| {
                                    open.set(false);
                                    intent_cb.call(crate::model::ChatIntent::OpenSettings {
                                        section: Some(crate::model::Section::Memory),
                                        folder: None,
                                    });
                                },
                                span { "Open Memory settings…" }
                                span { "→" }
                            }
                        }
                    }
                    div { class: "h-px bg-line/70" }
                    // Activity
                    div { class: "health-section flex flex-col gap-0.5 px-1", "data-section": "activity",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-faint text-[11px] uppercase tracking-wider font-medium", "Activity" }
                            span { class: "text-fg-dim text-[11.5px]", "{open_chats} open" }
                        }
                        div { class: "text-fg text-[11.5px]", "{active_summary}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;

    #[test]
    fn health_summary_maps_gateway_and_memory_states() {
        let open_link = LinkState::Open { address: "127.0.0.1:8700".into() };
        let ok_service = wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Ok,
            ok: true,
            issues: vec![],
            checked_at: "2026-12-27T17:00:00Z".into(),
        };
        let ok_mem = wire::MemoryInfo {
            launch_on: true,
            address: Some("http://127.0.0.1:9000".into()),
            service_health: Some(ok_service.clone()),
            ..Default::default()
        };
        let s = health_summary(&open_link, Some(&ok_mem), true);
        assert_eq!((s.level, s.dot_cls, s.badge_label), ("ok", "bg-green", "Healthy"));
        assert_eq!(s.memory_label, "Healthy");
        assert_eq!(s.memory_reason, None);
        assert!(s.tooltip.contains("Connected") && s.tooltip.contains("Memory caught up") && s.tooltip.contains("ACP v1"));

        // Configured store before first /health response arrives must show Checking (amber), NOT Healthy.
        let mut checking_mem = ok_mem.clone();
        checking_mem.service_health = None;
        let chk = health_summary(&open_link, Some(&checking_mem), true);
        assert_eq!((chk.level, chk.dot_cls, chk.badge_label), ("warn", "bg-yellow", "Checking"));
        assert_eq!(chk.memory_label, "Checking…");
        assert!(!chk.tooltip.contains("Memory caught up"));

        // Hard UI invariant: Memory service error turns dot RED even when uploads are 100% caught up
        // and capture sweep succeeded — and copy never says "Last sweep clean" or "Memory caught up".
        let mut err_svc_mem = ok_mem.clone();
        err_svc_mem.caught_up = Some(wire::MemoryCaughtUp {
            at: "2026-12-27T16:34:00Z".into(),
            pieces: 9650,
            caught_up: 9650,
            ..Default::default()
        });
        err_svc_mem.sweep = Some(wire::MemorySweep {
            at: "2026-12-27T16:34:00Z".into(),
            ok: true,
            warning: String::new(),
            report: String::new(),
            sent: String::new(),
        });
        err_svc_mem.service_health = Some(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Error,
            ok: false,
            issues: vec![
                wire::MemoryHealthIssue {
                    code: "pass_failed".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "Last hourly memory pass failed while saving new memories".into(),
                    since: Some("2026-12-27T16:27:38Z".into()),
                },
                wire::MemoryHealthIssue {
                    code: "hot_buffer_stalled".into(),
                    severity: wire::MemoryIssueSeverity::Error,
                    summary: "1,256 memories are waiting to flush after 2 passes".into(),
                    since: None,
                },
            ],
            checked_at: "2026-12-27T17:00:00Z".into(),
        });
        let es = health_summary(&open_link, Some(&err_svc_mem), true);
        assert_eq!((es.level, es.dot_cls, es.badge_label), ("error", "bg-red", "Error"));
        assert_eq!((es.memory_label.as_str(), es.memory_tone), ("Needs attention", "text-red"));
        assert_eq!(es.memory_issues.len(), 2);
        assert!(!es.tooltip.contains("Memory caught up"));
        assert!(es.tooltip.contains("Memory needs attention"));
        assert!(es.memory_sweep.as_deref().is_some_and(|w| w.starts_with("Capture sweep ok")));
        assert!(!es.memory_sweep.as_deref().unwrap_or_default().contains("Last sweep clean"));

        // Active Memory error still surfaces red even when local capture switch is paused.
        let es_paused = health_summary(&open_link, Some(&err_svc_mem), false);
        assert_eq!((es_paused.level, es_paused.dot_cls, es_paused.badge_label), ("error", "bg-red", "Error"));
        assert_eq!(es_paused.memory_label, "Needs attention");
        assert!(!es_paused.tooltip.contains("Memory paused"));

        // Unreachable Memory service flips dot red and tooltip says unreachable.
        let mut unreach_mem = ok_mem.clone();
        unreach_mem.service_health = Some(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Unreachable,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "memory_unreachable".into(),
                severity: wire::MemoryIssueSeverity::Error,
                summary: "Memory service is unreachable".into(),
                since: None,
            }],
            checked_at: "2026-12-27T17:00:00Z".into(),
        });
        let ur = health_summary(&open_link, Some(&unreach_mem), true);
        assert_eq!((ur.level, ur.dot_cls, ur.badge_label), ("error", "bg-red", "Error"));
        assert!(ur.tooltip.contains("Memory service unreachable"));

        // Memory service warning turns dot amber Attention and updates tooltip.
        let mut warn_svc_mem = ok_mem.clone();
        warn_svc_mem.service_health = Some(wire::MemoryServiceHealth {
            status: wire::MemoryHealthStatus::Warning,
            ok: false,
            issues: vec![wire::MemoryHealthIssue {
                code: "backup_overdue".into(),
                severity: wire::MemoryIssueSeverity::Warning,
                summary: "Daily memory backup is overdue".into(),
                since: None,
            }],
            checked_at: "2026-12-27T17:00:00Z".into(),
        });
        let ws = health_summary(&open_link, Some(&warn_svc_mem), true);
        assert_eq!((ws.level, ws.dot_cls, ws.badge_label), ("warn", "bg-yellow", "Attention"));
        assert_eq!(ws.memory_label, "Warning");
        assert!(!ws.tooltip.contains("Memory caught up"));
        assert!(ws.tooltip.contains("1 memory warning"));

        // Normal background sync (`behind > 0` with no errors or retries) must NOT raise amber Attention.
        let mut syncing_mem = ok_mem.clone();
        syncing_mem.caught_up = Some(wire::MemoryCaughtUp {
            at: "2026-01-15T00:00:00Z".into(),
            pieces: 10,
            caught_up: 8,
            behind: vec![
                wire::MemoryBehind { id: "a".into(), ..Default::default() },
                wire::MemoryBehind { id: "b".into(), ..Default::default() },
            ],
            ..Default::default()
        });
        let sy = health_summary(&open_link, Some(&syncing_mem), true);
        assert_eq!((sy.level, sy.dot_cls, sy.badge_label), ("ok", "bg-green", "Healthy"));
        assert_eq!(sy.memory_label, "Healthy");
        assert_eq!(sy.memory_reason, None);
        assert_eq!(sy.memory_sync.as_deref(), Some("8 / 10 caught up · 2 behind"));

        // Failed upload retry raises amber Attention, uses truthful "waiting to retry" wording,
        // and surfaces a 1-line plain-English reason directly under Memory.
        let mut warn_mem = ok_mem.clone();
        warn_mem.pending.push(wire::MemoryPending {
            id: "s1".into(),
            since: "2026-01-15T00:00:00Z".into(),
            attempts: 1,
            error: "connection refused on 127.0.0.1:8701".into(),
            next: "soon".into(),
        });
        let w = health_summary(&open_link, Some(&warn_mem), true);
        assert_eq!((w.level, w.dot_cls, w.badge_label), ("warn", "bg-yellow", "Attention"));
        assert_eq!(w.memory_label, "Attention");
        assert_eq!(w.memory_sync.as_deref(), Some("1 waiting to retry"));
        assert_eq!(
            w.memory_reason.as_deref(),
            Some("Retry failed: connection refused on 127.0.0.1:8701")
        );
        assert!(w.tooltip.contains("1 waiting to retry"));

        // Sweep warning raises amber Attention with the sweep warning as the 1-line reason.
        let mut sweep_mem = ok_mem.clone();
        sweep_mem.sweep = Some(wire::MemorySweep {
            at: "2026-01-15T12:34:00Z".into(),
            ok: true,
            warning: "2 conversations skipped because store returned HTTP 503".into(),
            report: String::new(),
            sent: String::new(),
        });
        let sw = health_summary(&open_link, Some(&sweep_mem), true);
        assert_eq!((sw.level, sw.badge_label), ("warn", "Attention"));
        assert_eq!(
            sw.memory_reason.as_deref(),
            Some("2 conversations skipped because store returned HTTP 503")
        );

        // Configured store with `why_not` raises amber Attention with the plain-English `why_not` reason.
        let mut why_mem = ok_mem.clone();
        why_mem.why_not = Some("the memory client is not installed".into());
        let wn = health_summary(&open_link, Some(&why_mem), true);
        assert_eq!((wn.level, wn.badge_label), ("warn", "Attention"));
        assert_eq!(wn.memory_reason.as_deref(), Some("the memory client is not installed"));

        // Sync check error raises amber Attention with truncated 1-line reason.
        let mut err_mem = ok_mem.clone();
        let long_err = format!("store check timed out after waiting for {}", "x".repeat(160));
        err_mem.caught_up = Some(wire::MemoryCaughtUp {
            error: Some(long_err),
            ..Default::default()
        });
        let er = health_summary(&open_link, Some(&err_mem), true);
        assert_eq!((er.level, er.badge_label), ("warn", "Attention"));
        let r = er.memory_reason.as_deref().expect("reason present");
        assert!(r.starts_with("Sync check failed: ") && r.ends_with('…'));
        assert!(r.chars().count() <= 120);

        let c = health_summary(&LinkState::Connecting, Some(&ok_mem), true);
        assert_eq!((c.level, c.dot_cls), ("warn", "bg-yellow"));

        let d = health_summary(&LinkState::Closed { reason: "lost".into() }, Some(&ok_mem), true);
        assert_eq!((d.level, d.dot_cls), ("error", "bg-red"));
    }
}

#[component]
fn EyeGlyph(off: bool) -> Element {
    rsx! {
        svg { width: "15", height: "15", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
            path { d: "M1.5 8s2.4-4.5 6.5-4.5S14.5 8 14.5 8 12.1 12.5 8 12.5 1.5 8 1.5 8z" }
            circle { cx: "8", cy: "8", r: "2" }
            if off { path { d: "M2.5 13.5l11-11" } }
        }
    }
}
