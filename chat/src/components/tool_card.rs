//! One tool call, one card: kind, target, state; input and output folded; an edit's diff; and,
//! while the agent waits for approval, the gate with the agent's own answers on keys 1–4.

use agent_client_protocol_schema::v1::{PermissionOptionKind, ToolKind};
use dioxus::prelude::*;

use super::{DiffView, FileLink};
use crate::model::{ChatIntent, Gate, Row, SessionLog, Settled, ToolInfo, ToolLine, now_ms};

pub fn kind_letter(k: ToolKind) -> (&'static str, &'static str, &'static str) {
    // (letter, label, colour class)
    match k {
        ToolKind::Read => ("R", "Read", "text-cyan"),
        ToolKind::Edit => ("E", "Edit", "text-yellow"),
        ToolKind::Delete => ("D", "Delete", "text-red"),
        ToolKind::Move => ("M", "Move", "text-yellow"),
        ToolKind::Search => ("S", "Search", "text-cyan"),
        ToolKind::Execute => ("$", "Run", "text-purple"),
        ToolKind::Think => ("T", "Think", "text-muted"),
        ToolKind::Fetch => ("F", "Fetch", "text-blue"),
        ToolKind::SwitchMode => ("⇄", "Mode", "text-purple"),
        _ => ("·", "Tool", "text-muted"),
    }
}

/// The call's input as an object; some agents send it as a JSON string.
fn input(t: &ToolInfo) -> Option<serde_json::Value> {
    match t.raw_input.as_ref()? {
        serde_json::Value::String(s) => serde_json::from_str(s).ok(),
        v => Some(v.clone()),
    }
}

/// The file a card is about, if it is about one: (path, line). A card over several files is
/// about none in its header; each name is a link of its own.
fn file_of(t: &ToolInfo) -> Option<(String, Option<u32>)> {
    if input(t).as_ref().and_then(|i| i.get("command")).is_some() || files_of(t).len() > 1 {
        return None;
    }
    if let Some((p, l)) = t.locations.first() {
        return Some((p.clone(), *l));
    }
    t.diffs.first().map(|d| (d.path.clone(), None))
}

/// The files an edit changed, once each, in the order its changes come. A card naming
/// more than one says "N files" and links every name; a command names no file.
pub fn files_of(t: &ToolInfo) -> Vec<String> {
    if input(t).as_ref().and_then(|i| i.get("command")).is_some() {
        return vec![];
    }
    let mut out: Vec<String> = Vec::new();
    for d in &t.diffs {
        if !out.contains(&d.path) {
            out.push(d.path.clone());
        }
    }
    out
}

/// What the card names: the file, the command, the number of files, or the title.
fn target(t: &ToolInfo) -> String {
    if let Some(cmd) = input(t).as_ref().and_then(|i| i.get("command")).and_then(|c| c.as_str()) {
        return cmd.to_owned();
    }
    let files = files_of(t);
    if files.len() > 1 {
        return format!("{} files", files.len());
    }
    if let Some((p, _)) = t.locations.first() {
        return p.clone();
    }
    if let Some(d) = t.diffs.first() {
        return d.path.clone();
    }
    t.title.clone()
}

fn short(path: &str, folder: &str) -> String {
    let s = path.strip_prefix(folder).map(|p| p.trim_start_matches('/').to_owned()).filter(|p| !p.is_empty()).unwrap_or_else(|| path.to_owned());
    // Safe-Share: a tool's target that is a path reads by the one rule for paths (a command is masked as text).
    if path.starts_with('/') && !path.contains(char::is_whitespace) {
        let file = s.rsplit('/').next().is_some_and(|n| n.contains('.'));
        return crate::safeshare::rel(folder, &s, file);
    }
    s
}

fn pretty(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn counts(t: &ToolInfo) -> Option<(usize, usize)> {
    if t.diffs.is_empty() {
        return None;
    }
    Some(t.diffs.iter().fold((0, 0), |(a, r), d| {
        let (x, y) = wire::diff::counts(d.old.as_deref().unwrap_or(""), &d.new);
        (a + x, r + y)
    }))
}

#[component]
pub fn ToolCard(row: ReadSignal<Row>, row_id: u64, log: SessionLog, on_intent: EventHandler<ChatIntent>) -> Element {
    // A sub-agent's step: its name on the card, the card's edge in its colour.
    let who = try_use_context::<super::branches::WhoCtx>();
    let Row::Tool(t) = &*row.read() else { return rsx! {} };
    let t = t.clone();
    // A delegation is drawn by its sub-agent's card; its tool card would say the same thing twice.
    if t.title == "delegate_task" && log.children.read().keys().any(|k| k.ends_with(&t.id)) {
        return rsx! {};
    }
    let folder = log.entry.read().folder.path.clone();
    let agent = log.entry.read().agent.0.rsplit('/').next().unwrap_or("agent").to_owned();
    let (letter, label, tone) = kind_letter(t.kind);
    let tgt = short(&target(&t), &folder);
    let n = counts(&t);
    let files = files_of(&t);
    let many_files = files.len() > 1;
    let sid = log.entry.read().session_id.0.to_string();
    // Edits show their diff unless closed; everything else opens on a click.
    let card_key = log.fold_key(row_id, "card");
    // Today's default, unless Settings folds them when they finish.
    let folding = crate::prefs::folding_here(&folder);
    let finished = matches!(t.status, ToolLine::Completed | ToolLine::Failed | ToolLine::NotRun) && !t.in_background();
    let os_blocked = t.blocked.is_some()
        || matches!(t.settled, Some(Settled::Pioneer { by: wire::perms::AnsweredBy::OsProtectionBlocked, .. }));
    let is_open = log.is_open(
        &card_key,
        if os_blocked {
            false
        } else {
            crate::prefs::tool_open(&folding, !t.diffs.is_empty() || !t.terminal.is_empty(), t.gate.is_some(), finished)
        },
    );
    let input_key = log.fold_key(row_id, "input");
    let input_open = log.is_open(&input_key, false);
    let output_key = log.fold_key(row_id, "output");
    let output_open = log.is_open(&output_key, t.diffs.is_empty());
    let page_key = log.fold_key(row_id, "page");
    let (state_cls, state_word) = match t.status {
        ToolLine::Completed => ("text-green", "✓".to_owned()),
        ToolLine::Failed => ("text-red", "failed".to_owned()),
        ToolLine::NotRun => ("text-faint", "not run".to_owned()),
        ToolLine::Running => ("text-blue", "running".to_owned()),
        ToolLine::WaitingForApproval => ("text-yellow", "waiting for approval".to_owned()),
        ToolLine::Pending => ("text-faint", "pending".to_owned()),
    };
    let settled = t.settled.clone().map(|s| match s {
        Settled::Answered { name, kind } => (if kind.starts_with("reject") { "text-red" } else { "text-green" }, name),
        Settled::Kept { rule } => (
            if rule.decision == wire::Decision::Reject { "text-red" } else { "text-green" },
            if rule.decision == wire::Decision::Reject { "kept answer: always reject".to_owned() } else { "kept answer: always allow".to_owned() },
        ),
        Settled::Pioneer { by, auto } => (
            match by {
                wire::perms::AnsweredBy::AcceptAll => "text-yellow",
                wire::perms::AnsweredBy::OsProtectionBlocked => "text-fg-dim",
                _ => "text-green",
            },
            if auto { by.words() } else { by.chosen_words() }.to_owned(),
        ),
    });
    // Let through by accept-all in this chat (`accept-all-in-this-chat`): an amber edge, as the design shows.
    let accepted_all = matches!(t.settled, Some(Settled::Pioneer { by: wire::perms::AnsweredBy::AcceptAll, .. }));
    if let Some(gate) = t.gate.clone() {
        return rsx! { PermissionGate { info: t.clone(), gate, log, agent, folder, on_intent } };
    }
    // A command moved into the background: its own state, until the command itself ends.
    let background = t.task.is_some();
    let status_word = match (&t.task, t.in_background()) {
        (_, true) => "background".to_owned(),
        (Some(task), false) => task.state.clone(),
        (None, false) => t.status.words().to_owned(),
    };
    let since = t.task.as_ref().map(|k| k.started_ms).filter(|ms| *ms > 0.0).or_else(|| log.at_of(row_id));
    rsx! {
        div { class: "tool-card card border border-line rounded-[9px] bg-panel overflow-hidden",
            "data-status": "{status_word}", "data-tool-call": "{t.id}",
            "data-os-blocked": if os_blocked { "yes" },
            style: who.as_ref().map(|w| format!("border-left: 3px solid {}; background: color-mix(in srgb, {} 5%, var(--color-panel))", w.colour, w.colour)).unwrap_or_else(|| if os_blocked { "border-left: 3px solid rgba(247, 118, 142, 0.65);".to_owned() } else if accepted_all { "border-left: 3px solid var(--color-yellow)".to_owned() } else { String::new() }),
            div { class: "tool-line flex items-center gap-2.5 h-[34px] px-3 text-[12.5px] cursor-pointer select-none",
                onclick: move |_| log.set_open(&card_key, !is_open),
                if let Some(w) = &who {
                    span { class: "who-chip shrink-0 font-semibold text-[11.5px]", style: "color: {w.colour}", "{w.name}" }
                }
                span { class: "ki size-5 rounded-[5px] grid place-items-center text-[11px] font-bold bg-card shrink-0 {tone}", "{letter}" }
                span { class: "text-fg-dim shrink-0", "{label}" }
                match file_of(&t) {
                    Some((path, line)) => rsx! {
                        span { class: "min-w-0 truncate", onclick: move |e| e.stop_propagation(),
                            FileLink { session_id: log.entry.read().session_id.0.to_string(), path, line, label: tgt.clone(),
                                class: "font-mono text-[12px] text-fg-strong", on_intent }
                        }
                    },
                    None => rsx! { span { class: "font-mono text-[12px] text-fg-strong truncate min-w-0", title: "{t.title}", "{tgt}" } },
                }
                span { class: "ml-auto flex items-center gap-2.5 text-faint text-[11.5px] shrink-0",
                    if let Some((a, r)) = n {
                        span { class: "text-green", "+{a}" }
                        span { class: "text-red", "−{r}" }
                    }
                    if t.images.len() > 1 {
                        span { class: "tool-image-count", "{t.images.len()} images" }
                    }
                    if let Some((cls, words)) = settled {
                        if os_blocked {
                            span {
                                class: "settled os-blocked-pill inline-flex items-center rounded-full whitespace-nowrap shrink-0 {cls}",
                                style: "font-size: 11px; line-height: 1; padding: 3px 8px; background: rgba(247, 118, 142, 0.12); border: 1px solid rgba(247, 118, 142, 0.35);",
                                "{words}"
                            }
                        } else {
                            span { class: "settled {cls}", "{words}" }
                        }
                    }
                    if background {
                        BgState { task: t.task.clone(), since, folder: folder.clone(), on_intent }
                    } else {
                        span { class: "tool-state {state_cls}", "{state_word}" }
                    }
                    span { class: "text-ghost", if is_open { "▾" } else { "▸" } }
                }
            }
            if os_blocked && !is_open {
                {
                    let root_label = t.blocked.as_ref().map(|b| b.root.as_str()).unwrap_or("protected secret directory");
                    rsx! {
                        div { class: "os-blocked-subtitle px-3 pb-2 -mt-0.5 text-[11.5px] text-faint truncate",
                            "Protected secret directory ({root_label}) is blocked by OS file protection — run sensitive steps directly in your terminal."
                        }
                    }
                }
            }
            // A call of the service tool: the service as it is now, Open in Services.
            if let Some((_, name, at)) = super::services::service_call(&t.title, input(&t).as_ref()) {
                super::services::ServiceOnCard { name, folder: at.unwrap_or_else(|| folder.clone()), chat: sid.clone(), pane: None, on_intent }
            }
            if !t.images.is_empty() {
                ToolImages { images: t.images.clone(), folder: folder.clone(), on_intent }
            }
            // The videos its output names, each opening over the chat.
            {
                let vids = super::video::tool_output_videos(&t);
                rsx! {
                    if !vids.is_empty() {
                        super::video::ToolVideos { paths: vids, session: sid.clone(), on_intent }
                    }
                }
            }
            if many_files && !is_open {
                // Closed, a card over several files names each under its header, each a link.
                div { class: "edit-files flex flex-wrap items-center gap-x-2 gap-y-0.5 pl-[50px] pr-3 pb-2 -mt-1 text-[12px]",
                    for (i, path) in files.iter().enumerate() {
                        span { key: "{path}", class: "edit-file inline-flex items-center gap-x-2 min-w-0",
                            if i > 0 { span { class: "text-ghost", "·" } }
                            span { class: "min-w-0 truncate",
                                FileLink { session_id: sid.clone(), path: path.clone(), label: short(path, &folder),
                                    class: "font-mono text-[12px] text-fg-soft", on_intent }
                            }
                        }
                    }
                }
            }
            if is_open {
                if let Some(notice) = &t.blocked {
                    div { class: "os-blocked-detail border-t border-raised px-3 py-2.5 flex flex-col gap-1.5 text-[12px] bg-bg/40",
                        div { class: "flex items-baseline gap-2",
                            span { class: "shrink-0 text-faint text-[11px] uppercase tracking-wide", style: "width: 78px;", "Action" }
                            span { class: "font-mono text-fg-strong min-w-0 truncate", "{notice.root}" }
                        }
                        div { class: "flex items-baseline gap-2",
                            span { class: "shrink-0 text-faint text-[11px] uppercase tracking-wide", style: "width: 78px;", "Policy" }
                            span { class: "text-fg-dim min-w-0", "{notice.reason}" }
                        }
                        div { class: "flex items-baseline gap-2",
                            span { class: "shrink-0 text-faint text-[11px] uppercase tracking-wide", style: "width: 78px;", "Privacy" }
                            span { class: "text-fg-dim min-w-0", "No secret contents were read or sent to the agent. Run sensitive key or credential steps directly in your own terminal." }
                        }
                    }
                }
                for (i, d) in t.diffs.iter().enumerate() {
                    {
                        // Over several files, the line the agent gave for this one; else the card's.
                        let at = if many_files { t.locations.iter().find(|(p, _)| *p == d.path) } else { t.locations.first() };
                        let start = at.and_then(|(_, l)| *l).unwrap_or(1) as usize;
                        let (a, r) = wire::diff::counts(d.old.as_deref().unwrap_or(""), &d.new);
                        rsx! {
                            div { key: "{i}", class: "border-t border-raised",
                                if many_files {
                                    // Opened, each change has its file's name (a link) and its own counts above it.
                                    div { class: "diff-file flex items-center gap-2.5 h-[30px] px-3 border-b border-raised text-[12px]",
                                        "data-path": "{d.path}",
                                        span { class: "min-w-0 truncate",
                                            FileLink { session_id: sid.clone(), path: d.path.clone(), label: short(&d.path, &folder),
                                                class: "font-mono text-[12px] text-fg-strong", on_intent }
                                        }
                                        span { class: "ml-auto flex items-center gap-2 text-[11.5px] shrink-0",
                                            span { class: "text-green", "+{a}" }
                                            span { class: "text-red", "−{r}" }
                                        }
                                    }
                                }
                                DiffView { old: d.old.clone(), new: d.new.clone(), start_line: start.max(1) }
                            }
                        }
                    }
                }
                // Input and output stay folded inside the open card; the diff is what an edit shows.
                if let Some(i) = &t.raw_input {
                    details { class: "fold-io border-t border-raised px-3 py-1.5", open: input_open,
                        summary { class: "cursor-pointer text-faint text-[11px] uppercase tracking-wide select-none",
                            onclick: move |e| { e.prevent_default(); log.set_open(&input_key, !input_open); },
                            "Input"
                        }
                        pre { class: "mt-1 font-mono text-[11.5px] leading-[18px] text-fg-soft whitespace-pre-wrap max-h-60 overflow-auto", "{pretty(i)}" }
                    }
                }
                if let Some(bytes) = t.evicted {
                    div { class: "evicted-out border-t border-raised px-3 py-2 bg-code text-faint text-[11.5px]",
                        "output · {bytes / 1024} KB · loading"
                    }
                } else if !t.terminal.is_empty() {
                    // A command's output as it streams (Codex and Claude send it in `_meta`).
                    div { class: "terminal-out border-t border-raised px-3 py-2 bg-code",
                        // Safe-Share: in a window that is on, the unfinished last word of output still
                        // streaming is held until it ends, so half a key or path is never drawn.
                        Paged { text: if crate::safeshare::on() && t.exit_code.is_none() && matches!(t.status, crate::model::ToolLine::Pending | crate::model::ToolLine::Running) { crate::safeshare::hold_unfinished(&t.terminal).to_owned() } else { t.terminal.clone() }, tail: true, log, fold: page_key.clone() }
                        if let Some(code) = t.exit_code {
                            div { class: if code == 0 { "mt-1 text-green text-[11px]" } else { "mt-1 text-red text-[11px]" }, "exit {code}" }
                        }
                    }
                } else if t.raw_output.is_some() || !t.text.is_empty() {
                    details { class: "fold-io border-t border-raised px-3 py-1.5 bg-code", open: output_open,
                        summary { class: "cursor-pointer text-faint text-[11px] uppercase tracking-wide select-none",
                            onclick: move |e| { e.prevent_default(); log.set_open(&output_key, !output_open); },
                            "Output"
                        }
                        div { class: "mt-1",
                            Paged { text: t.raw_output.as_ref().map(wire::shows::output_words).unwrap_or_else(|| t.text.join("\n")), tail: false, log, fold: page_key.clone() }
                        }
                    }
                }
            }
        }
    }
}

/// A background command's state on its card: while it runs, the turning ring, "running in the
/// background", its clock and Stop; once it ends, how (finished, failed or stopped), the agent's summary
/// and the exit code it names, when it does. Output opens what it wrote, when the agent says where.
#[component]
fn BgState(task: Option<wire::TaskEntry>, since: Option<f64>, folder: String, on_intent: EventHandler<ChatIntent>) -> Element {
    let mut now = use_signal(now_ms);
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(1000).await;
            now.set(now_ms());
        }
    });
    let running = task.as_ref().is_none_or(|t| t.running());
    let start = since.unwrap_or_else(|| *now.peek());
    let end = task.as_ref().and_then(|t| t.ended_ms).unwrap_or_else(|| now());
    let secs = ((end - start) / 1000.0).max(0.0) as i64;
    let clock = format!("{}:{:02}", secs / 60, secs % 60);
    let name = task.as_ref().map(|t| t.name.clone()).unwrap_or_default();
    let output = task.as_ref().and_then(|t| t.output_path.clone());
    let (cls, words) = match &task {
        None => ("text-blue", "running in the background".to_owned()),
        Some(t) if t.running() => ("text-blue", "running in the background".to_owned()),
        Some(t) => (
            match t.state.as_str() {
                "completed" => "text-green",
                "failed" => "text-red",
                _ => "text-fg-dim",
            },
            {
                let mut w = t.end_word().to_owned();
                if let Some(code) = t.exit_code {
                    w += &format!(" · exit {code}");
                }
                if let Some(s) = t.summary.as_ref().filter(|s| !s.trim().is_empty()) {
                    w += &format!(" · {}", s.trim());
                } else if t.unfollowed {
                    w += " · no longer followed";
                }
                w
            },
        ),
    };
    rsx! {
        span { class: "bg-state inline-flex items-center gap-1.5 min-w-0 max-w-[420px] {cls}", "data-state": if running { "running" } else { "ended" },
            title: if name.is_empty() { "A command the agent moved into the background".to_owned() } else { format!("{name} · a command the agent moved into the background") },
            if running {
                super::WorkRing { colour: "var(--color-blue)", size: 9 }
            }
            span { class: "truncate", "{words}" }
            span { class: "bg-clock font-mono text-faint shrink-0", "{clock}" }
        }
        if let Some(path) = output {
            button { class: "task-output h-[22px] px-2 rounded-md border border-line2 bg-card text-fg text-[11px] cursor-pointer hover:border-blue/60 shrink-0",
                title: "What it has written so far, in Code beside the chat",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    on_intent.call(ChatIntent::OpenInCode { folder: folder.clone(), path: path.clone(), line: None, from_pane: None });
                },
                "Output"
            }
        }
    }
}

/// The pictures a tool returned, under its line whether the card is open or closed: one at
/// most 220 px high and the card's width, in proportion, with its size; several in one row of the same
/// height that scrolls sideways. Each loads when it scrolls into view; a click opens it over the chat's
/// pane, where ← → step through the chat's pictures.
#[component]
fn ToolImages(images: Vec<wire::shows::ToolImage>, folder: String, on_intent: EventHandler<ChatIntent>) -> Element {
    let one = images.len() == 1;
    let row_h = images.iter().map(|i| i.h).filter(|h| *h > 0).min().unwrap_or(220).min(220);
    let img_menu = try_use_context::<super::image_copy::ImageMenuCtx>();
    let mut copied_file = use_signal(|| None::<String>);
    let copy_status = use_signal(super::image_copy::CopyStatus::default);
    rsx! {
        div { class: if one { "tool-images flex flex-col items-start gap-[5px] pl-[42px] pr-3 pb-3 pt-0.5 min-w-0" } else { "tool-images tool-images-row flex gap-2 pl-[42px] pr-3 pb-3.5 pt-0.5 overflow-x-auto min-w-0" },
            "data-count": "{images.len()}",
            for img in images.iter() {
                {
                    let file = img.file.clone();
                    let file_c = file.clone();
                    let file_ctx = file.clone();
                    let file_copy = file.clone();
                    let folder = folder.clone();
                    let folder_ctx = folder.clone();
                    let words = wire::shows::image_words(img.w, img.h, img.bytes);
                    let alt = img.name.clone().or_else(|| img.path.clone()).unwrap_or_else(|| "picture".into());
                    let style = if one {
                        "display:block; max-width:100%; max-height:220px; width:auto; height:auto".to_owned()
                    } else if img.w > 0 && img.h > 0 {
                        format!("display:block; height:{row_h}px; width:{}px; flex:0 0 auto", (img.w as f64 * row_h as f64 / img.h as f64).round())
                    } else {
                        format!("display:block; height:{row_h}px; width:auto; flex:0 0 auto")
                    };
                    let raw_url = format!("{}/{file}", wire::IMAGES_PATH);
                    let raw_url_ctx = raw_url.clone();
                    let raw_url_copy = raw_url.clone();
                    let img_src = crate::link::auth_asset_url(&raw_url);
                    let st = copy_status();
                    let is_this_copied = copied_file().as_deref() == Some(file.as_str()) && st.is_copied();
                    let is_this_failed = copied_file().as_deref() == Some(file.as_str()) && st.failed_reason().is_some();
                    let copy_btn_cls = if is_this_copied {
                        "opacity-100 border-green/70 bg-bg/95 text-green"
                    } else if is_this_failed {
                        "opacity-100 border-red/70 bg-bg/95 text-red"
                    } else {
                        "opacity-0 group-hover:opacity-100 focus-visible:opacity-100 border-line2 bg-bg/90 text-fg hover:border-blue"
                    };
                    let copy_label = if is_this_copied { "Copied" } else if is_this_failed { "Copy failed" } else { "Copy" };
                    let copy_title = if is_this_failed {
                        st.failed_reason().unwrap_or("Copy failed").to_owned()
                    } else {
                        "Copy image to clipboard".to_owned()
                    };
                    rsx! {
                        div {
                            key: "{file}",
                            class: "tool-image-wrap group relative inline-block shrink-0 max-w-full",
                            oncontextmenu: move |e: MouseEvent| {
                                if e.modifiers().shift() {
                                    return;
                                }
                                e.prevent_default();
                                e.stop_propagation();
                                use dioxus::web::WebEventExt;
                                use wasm_bindgen::JsCast;
                                let from = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).and_then(|el| super::file_link::pane_at(&el));
                                let pt = e.client_coordinates();
                                copied_file.set(Some(file_ctx.clone()));
                                super::image_copy::open_image_menu(
                                    img_menu,
                                    super::image_copy::ImageMenuReq {
                                        x: pt.x,
                                        y: pt.y,
                                        url: raw_url_ctx.clone(),
                                        status: copy_status,
                                        open: Some(super::image_copy::ImageMenuOpen::InCode {
                                            folder: folder_ctx.clone(),
                                            file: file_ctx.clone(),
                                            from_pane: from,
                                        }),
                                    },
                                );
                            },
                            button { class: "tool-image block p-0 m-0 bg-transparent border-0 cursor-zoom-in shrink-0 max-w-full text-left",
                                "data-file": "{file}", "data-w": "{img.w}", "data-h": "{img.h}", "data-bytes": "{img.bytes}",
                                title: "{alt} · {words} · click to look at it over the chat",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    use dioxus::web::WebEventExt;
                                    use wasm_bindgen::JsCast;
                                    let from = e.as_web_event().target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).and_then(|el| super::file_link::pane_at(&el));
                                    on_intent.call(ChatIntent::OpenInCode { folder: folder.clone(), path: format!("{}{}", wire::shows::CHAT_PICTURE, file_c), line: None, from_pane: from });
                                },
                                img { class: "tool-image-img rounded-[6px] border border-line bg-code", src: "{img_src}", loading: "lazy", decoding: "async",
                                    width: "{img.w}", height: "{img.h}", alt: "{alt}", draggable: "false", style: "{style}" }
                            }
                            button {
                                r#type: "button",
                                class: "img-copy-btn absolute top-1.5 right-1.5 h-6 px-2 inline-flex items-center gap-1 rounded-[6px] border text-[11px] leading-none cursor-pointer shadow-sm transition-opacity {copy_btn_cls}",
                                "data-copied": if is_this_copied { "yes" } else { "no" },
                                "aria-label": "Copy image",
                                title: "{copy_title}",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    copied_file.set(Some(file_copy.clone()));
                                    super::image_copy::trigger_copy_image(raw_url_copy.clone(), copy_status);
                                },
                                span { class: "flex", super::CopyIcon {} }
                                span { "{copy_label}" }
                            }
                        }
                        if one {
                            span { class: "tool-image-words text-faint text-[11px]", "{words}" }
                        }
                    }
                }
            }
        }
    }
}

/// Output over this many bytes is collapsed (rule 3).
const COLLAPSE: usize = 8 * 1024;
/// One page of the full output.
const SLICE: usize = 64 * 1024;

/// The largest char boundary at or below `i`.
fn floor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// A tool's output. Up to 8 KB shows whole; over it, 40 lines (the last for a command, the first
/// otherwise, never more than 8 KB) with "show all", which pages through the output in 64 KB
/// slices, one slice in the page at a time.
#[component]
/// Which page shows is kept in the log under `fold`, like the cards' folds.
fn Paged(text: String, tail: bool, log: SessionLog, fold: String) -> Element {
    let page = { let f = fold.clone(); move || log.page(&f) };
    let pre = "font-mono text-[11.5px] leading-[18px] text-fg-soft whitespace-pre-wrap max-h-72 overflow-auto";
    // Over 8 KB, or over the line count Settings gives, it folds to that many lines.
    let Some(keep_lines) = crate::prefs::output_fold(&crate::prefs::folding_here(""), text.len(), text.lines().count()) else {
        return rsx! { pre { class: "{pre}", "{text}" } };
    };
    let kb = text.len() / 1024;
    let size = if kb > 0 { format!("{kb} KB") } else { format!("{} bytes", text.len()) };
    let pages = text.len().div_ceil(SLICE);
    match page() {
        None => {
            let shown = if tail {
                let mut cut = text.len();
                let mut start = 0;
                for _ in 0..keep_lines {
                    match text[..cut].rfind('\n') {
                        Some(p) => {
                            cut = p;
                            start = p + 1;
                        }
                        None => {
                            start = 0;
                            break;
                        }
                    }
                }
                let start = start.max(floor(&text, text.len().saturating_sub(COLLAPSE)));
                let start = (start..=text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(text.len());
                &text[start..]
            } else {
                let end = text.match_indices('\n').nth(keep_lines - 1).map(|(i, _)| i).unwrap_or(text.len());
                &text[..floor(&text, end.min(COLLAPSE))]
            };
            rsx! {
                div { class: "paged-out",
                    if tail { div { class: "text-faint text-[11px] pb-1", "… earlier output hidden" } }
                    pre { class: "{pre}", "{shown}" }
                    button { class: "show-all mt-1 text-blue text-[11.5px] cursor-pointer hover:underline",
                        onclick: { let f = fold.clone(); move |_| log.set_page(&f, Some(if tail { pages - 1 } else { 0 })) },
                        if tail { "last {keep_lines} lines of {size} · show all" } else { "first {keep_lines} lines of {size} · show all" }
                    }
                }
            }
        }
        Some(p) => {
            let a = floor(&text, p * SLICE);
            let b = floor(&text, (p + 1) * SLICE);
            let slice = &text[a..b];
            rsx! {
                div { class: "paged-out",
                    div { class: "flex items-center gap-3 pb-1 text-faint text-[11px]",
                        "page {p + 1} of {pages} · {kb} KB"
                        button { class: "page-prev cursor-pointer hover:text-fg disabled:opacity-40", disabled: p == 0, onclick: { let f = fold.clone(); move |_| log.set_page(&f, Some(p - 1)) }, "← earlier" }
                        button { class: "page-next cursor-pointer hover:text-fg disabled:opacity-40", disabled: p + 1 >= pages, onclick: { let f = fold.clone(); move |_| log.set_page(&f, Some(p + 1)) }, "later →" }
                        button { class: "ml-auto cursor-pointer hover:text-fg", onclick: { let f = fold.clone(); move |_| log.set_page(&f, None) }, "collapse" }
                    }
                    pre { class: "{pre}", "{slice}" }
                }
            }
        }
    }
}

/// What each of the agent's four answers covers, in words (our harness's scopes).
fn sublabel(kind: PermissionOptionKind, g: &Gate, agent: &str, folder_name: &str) -> String {
    let thing = match g.category.as_str() {
        "edit" => "edit",
        "command" => "command",
        _ => "call",
    };
    match kind {
        // Codex's and Claude's answers say what they cover in their own names.
        _ if g.category.is_empty() => String::new(),
        PermissionOptionKind::AllowOnce => format!("this {thing} only"),
        PermissionOptionKind::AllowAlways => match g.category.as_str() {
            "edit" => format!("{agent}'s edits in {folder_name}"),
            "command" => format!("this exact command in {folder_name}"),
            "other" => format!("{} in {folder_name}", g.tool),
            _ => String::new(),
        },
        PermissionOptionKind::RejectOnce if g.category.is_empty() => String::new(),
        PermissionOptionKind::RejectOnce => format!("tell {agent} no"),
        PermissionOptionKind::RejectAlways => match g.category.as_str() {
            "edit" => format!("no edits by {agent} here"),
            "command" => "never this command here".into(),
            "other" => format!("never {} here", g.tool),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// What each answer of a card with Pioneer's answers covers, in a few words: every tile one short line, so the
/// tiles read evenly (B; the design's card).
fn pioneer_sublabel(option_id: &str, kind: PermissionOptionKind, g: &Gate, info: &ToolInfo, agent: &str) -> String {
    let what = if g.command.is_some() || info.kind == ToolKind::Execute && !is_mcp(info) { "command" } else { "tool" };
    match (option_id, kind) {
        (wire::perms::ALWAYS_ALLOW_ID, _) => format!("this exact {what}"),
        (wire::perms::ACCEPT_ALL_ID, _) => "every call in this chat".into(),
        (wire::perms::BREAK_GLASS_ID, _) => "runs once outside the OS sandbox".into(),
        (wire::perms::FOLDER_GRANT_ALLOW_ID, _) => "saves exception & allows now".into(),
        (wire::perms::FOLDER_GRANT_RESTART_ID, _) => "saves exception & restarts chat".into(),
        (wire::perms::FOLDER_GRANT_SAVE_DENY_ID, _) => "saves for next restart · denies now".into(),
        (_, PermissionOptionKind::AllowOnce) => format!("this {what} only"),
        (_, PermissionOptionKind::RejectOnce) => format!("tell {agent} no"),
        (_, PermissionOptionKind::RejectAlways) => format!("never this {what} here"),
        _ => String::new(),
    }
}

/// Whether the call names an MCP server and tool in its input (a tool, not a shell command).
fn is_mcp(info: &ToolInfo) -> bool {
    info.raw_input.as_ref().and_then(|v| v.as_object()).is_some_and(|o| {
        o.keys().any(|k| {
            let k: String = k.chars().filter(|c| *c != '_' && *c != '-').collect::<String>().to_lowercase();
            k == "server" || k == "servername"
        })
    })
}

fn risk_tone(r: wire::perms::Risk) -> &'static str {
    match r {
        wire::perms::Risk::SafeRead => "border-gate-dim/70 text-fg-soft",
        wire::perms::Risk::Changes => "border-yellow/70 text-yellow",
        wire::perms::Risk::Dangerous | wire::perms::Risk::Unclear => "border-red/70 text-red",
    }
}

fn risk_id(r: wire::perms::Risk) -> &'static str {
    match r {
        wire::perms::Risk::SafeRead => "safe_read",
        wire::perms::Risk::Changes => "changes",
        wire::perms::Risk::Dangerous => "dangerous",
        wire::perms::Risk::Unclear => "unclear",
    }
}

/// A judged command's parts (`always-allow-by-risk`): one line each with its level and why, `allowed · <rule>` when a
/// rule covers it; then what Always allow will save, as chips to widen or narrow (the default picked).
#[component]
fn RiskParts(card: wire::perms::RiskCard, picks: Signal<Vec<usize>>, show_chips: bool, #[props(default)] show_reason: bool) -> Element {
    let several = card.pieces.len() > 1;
    let saves: Vec<(usize, wire::perms::RiskPiece)> = card.to_save().into_iter().cloned().enumerate().collect();
    rsx! {
        div { class: "gate-risk-parts mx-3.5 mb-2.5 flex flex-col gap-1 text-[12px]",
            if show_reason && card.risk.always_asks() && !card.reason.is_empty() {
                div { class: "gate-risk-reason text-red font-semibold", "{card.reason} · always asks, Accept all included" }
            }
            if several || card.pieces.iter().any(|p| p.allowed_by.is_some() || !p.reason.is_empty()) {
                for (i, p) in card.pieces.iter().enumerate() {
                    div { key: "{i}", class: "gate-risk-part flex flex-wrap items-baseline gap-x-2 min-w-0",
                        span { class: "shrink-0 text-[10px] font-semibold px-1 rounded-[3px] border {risk_tone(p.risk)}", "{p.badge()}" }
                        span { class: "font-mono text-fg-strong truncate min-w-0", title: "{p.text}", "{p.text}" }
                        if let Some(by) = &p.allowed_by {
                            span { class: "gate-risk-allowed shrink-0 text-green text-[11.5px]", "allowed · {by}" }
                        } else if !p.reason.is_empty() {
                            span { class: "shrink-0 text-gate-dim text-[11.5px]", "{p.reason}" }
                        }
                    }
                }
            }
            if show_chips && !saves.is_empty() {
                div { class: "gate-risk-saves flex flex-col gap-1 mt-1",
                    span { class: "text-gate-dim text-[11.5px]", "Always allow will save" }
                    for (k, p) in saves.into_iter() {
                        div { key: "{k}", class: "flex flex-wrap items-center gap-1.5",
                            for (j, c) in p.chips.iter().enumerate() {
                                {
                                    let on = picks.read().get(k).copied().unwrap_or(0) == j;
                                    let cls = if c.disabled { "gate-chip font-mono text-[11.5px] px-1.5 py-px rounded-[4px] border border-gate-edge text-gate-dim/60 line-through cursor-not-allowed" } else if on { "gate-chip on font-mono text-[11.5px] px-1.5 py-px rounded-[4px] border border-yellow bg-yellow/15 text-fg-strong cursor-pointer" } else { "gate-chip font-mono text-[11.5px] px-1.5 py-px rounded-[4px] border border-gate-edge text-fg-soft cursor-pointer hover:text-fg-strong" };
                                    let disabled = c.disabled;
                                    let why = if disabled { "too wide: it would allow every subcommand" } else { "" };
                                    rsx! {
                                        button { key: "{j}", class: "{cls}", tabindex: "-1", disabled, title: "{why}",
                                            "aria-pressed": "{on}",
                                            onclick: move |e| {
                                                e.stop_propagation();
                                                let mut v = picks.peek().clone();
                                                if v.len() <= k { v.resize(k + 1, 0); }
                                                v[k] = j;
                                                picks.set(v);
                                            },
                                            "{c.label}"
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

/// One box on the card's agent line.
#[component]
fn MaskBox(on: bool) -> Element {
    rsx! {
        span { class: if on { "size-3.5 rounded-[3px] grid place-items-center text-[10px] font-bold bg-yellow text-gate-go-ink" } else { "size-3.5 rounded-[3px] border border-gate-dim/70" },
            if on { "✓" }
        }
    }
}

#[component]
pub fn PermissionGate(
    info: ToolInfo,
    gate: Gate,
    log: SessionLog,
    agent: String,
    folder: String,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let mut chosen = use_signal(|| 0usize);
    let shared_clock = try_use_context::<super::approval_tray::ApprovalClockCtx>().map(|c| c.0);
    let mut tick = use_signal(|| 0u32);
    use_future(move || async move {
        if shared_clock.is_some() {
            return;
        }
        loop {
            crate::clock::sleep_ms(1000).await;
            tick += 1;
        }
    });
    let now_u64 = shared_clock.map(|c| c()).unwrap_or_else(|| {
        let _ = tick();
        now_ms().max(0.0) as u64
    });
    let since_u64 = gate.since_ms.max(0.0) as u64;
    let secs = now_u64.saturating_sub(since_u64) / 1000;
    let waited = format!("{}:{:02}", secs / 60, secs % 60);
    let this_agent = log.entry.read().agent.clone();
    let mcp_bounded = crate::agents::mcp_bounded_approval_of(&this_agent.0);
    let gate_timer = super::approval_tray::gate_timer_state(
        since_u64,
        gate.deadline_ms,
        gate.timeout_secs,
        mcp_bounded,
        now_u64,
    );
    let expired = gate_timer.expired;
    let folder_name = folder.rsplit('/').next().unwrap_or(&folder).to_owned();
    let (letter, _, tone) = kind_letter(info.kind);
    let plan_text = input(&info).as_ref().and_then(|i| i.get("plan")).and_then(|p| p.as_str()).map(str::to_owned);
    let verb = match (gate.category.as_str(), info.kind) {
        (_, ToolKind::SwitchMode) => "asks:".to_owned(),
        ("edit", _) => "wants to edit".to_owned(),
        ("command", _) => "wants to run a command".to_owned(),
        (_, ToolKind::Edit) => "wants to edit".to_owned(),
        (_, ToolKind::Execute) => "wants to run".to_owned(),
        _ => "wants to use".to_owned(),
    };
    let tgt = if info.kind == ToolKind::SwitchMode { info.title.clone() } else { short(&target(&info), &folder) };
    let n = counts(&info);
    let options = gate.options.clone();
    let many = options.len() > 4;
    let session_id = log.entry.read().session_id.clone();
    let tool_call_id = info.id.clone();
    let request_id = gate.request_id.clone();
    // A card with Pioneer's answers (B; `pioneer-permission-overrides`): its Always allow carries the agents ticked on
    // the line under the answers, "just this agent" first. Off, or the agent's own card: as before.
    let pioneer = gate.pioneer;
    let has_always = pioneer && options.iter().any(|o| o.option_id.0.as_ref() == wire::perms::ALWAYS_ALLOW_ID);
    let risk = if pioneer { gate.risk.clone() } else { None };
    let break_glass = if pioneer { gate.break_glass.clone() } else { None };
    let folder_grant = if pioneer { gate.folder_grant.clone() } else { None };
    let dangerous = break_glass.is_some() || risk.as_ref().is_some_and(|r| r.risk.always_asks());
    let picks = use_signal({
        let r = risk.clone();
        move || r.map(|r| r.to_save().iter().map(|p| p.chosen).collect::<Vec<usize>>()).unwrap_or_default()
    });
    let mut mask = use_signal({
        let a = this_agent.clone();
        move || wire::perms::Mask::just(&a)
    });
    let mut host_pw = use_signal(String::new);
    // Clean Application Grant scope (`This Chat` | `This Project` | `All Projects`) when `Always allow` is chosen under `acp-clean-core`.
    let chat_folder = log.entry.read().folder.path.clone();
    let mut grant_scope_choice = use_signal(|| 1u8); // 0 = Chat, 1 = Project, 2 = Global
    // Honest inline folder exception state (always initialized unconditionally — Dioxus hook order invariant).
    let mut fg_path = use_signal({
        let p = folder_grant.as_ref().map(|f| f.suggested_path.clone()).unwrap_or_default();
        move || p
    });
    let mut fg_access = use_signal({
        let a = folder_grant.as_ref().map(|f| f.default_access).unwrap_or(wire::perms::DiskAccess::READ);
        move || a
    });
    let mut fg_global = use_signal(|| false);
    let agent_list: Vec<(wire::AgentId, String)> = try_use_context::<super::open_box::OpenCtx>()
        .map(|c| {
            let all = c.registry.read().agents.clone();
            let ext = crate::agents::external_agents(&all);
            let list = if ext.is_empty() { all } else { ext };
            list.into_iter().map(|a| (a.id, a.label)).collect()
        })
        .unwrap_or_default();
    let boxes = crate::perms::card_agents(&agent_list, &this_agent);
    let answer = {
        let options = options.clone();
        let risk_answer = risk.clone();
        let sid_scope = session_id.0.to_string();
        let folder_scope = chat_folder.clone();
        move |i: usize| {
            if let Some(o) = options.get(i) {
                if pioneer {
                    let is_bg = o.option_id.0.as_ref() == wire::perms::BREAK_GLASS_ID;
                    let auth = if is_bg {
                        let s = host_pw.peek().clone();
                        host_pw.set(String::new());
                        if s.is_empty() { None } else { Some(s) }
                    } else {
                        host_pw.set(String::new());
                        None
                    };
                    let gs = if o.option_id.0.as_ref() == wire::perms::ALWAYS_ALLOW_ID {
                        Some(match *grant_scope_choice.peek() {
                            0 => wire::perms::GrantScope::Chat { session_id: sid_scope.clone() },
                            2 => wire::perms::GrantScope::Global,
                            _ => wire::perms::GrantScope::Project { folder: folder_scope.clone() },
                        })
                    } else {
                        None
                    };
                    let fg_choice = if matches!(
                        o.option_id.0.as_ref(),
                        wire::perms::FOLDER_GRANT_ALLOW_ID
                            | wire::perms::FOLDER_GRANT_RESTART_ID
                            | wire::perms::FOLDER_GRANT_SAVE_DENY_ID
                    ) {
                        let p = fg_path.peek().trim().to_owned();
                        if p.is_empty() {
                            None
                        } else {
                            Some(wire::perms::InlineFolderGrantChoice {
                                path: p,
                                access: *fg_access.peek(),
                                scope: if *fg_global.peek() {
                                    wire::perms::GrantScope::Global
                                } else {
                                    wire::perms::GrantScope::Project { folder: folder_scope.clone() }
                                },
                            })
                        }
                    } else {
                        None
                    };
                    on_intent.call(ChatIntent::AnswerPioneer {
                        session_id: session_id.clone(),
                        tool_call_id: tool_call_id.clone(),
                        request_id: request_id.clone(),
                        option_id: o.option_id.0.to_string(),
                        mask: mask.peek().clone(),
                        rules: match &risk_answer {
                            Some(r) if o.option_id.0.as_ref() == wire::perms::ALWAYS_ALLOW_ID => crate::perms::picked_rules(r, &picks.peek()),
                            _ => Vec::new(),
                        },
                        host_auth: auth,
                        grant_scope: gs,
                        folder_grant_choice: fg_choice,
                    });
                } else {
                    on_intent.call(ChatIntent::Answer {
                        session_id: session_id.clone(),
                        tool_call_id: tool_call_id.clone(),
                        request_id: request_id.clone(),
                        option_id: o.option_id.0.to_string(),
                    });
                }
            }
        }
    };
    let approval_gated = try_use_context::<crate::features::display_host::PaneApprovalGateCtx>()
        .is_some_and(|c| (c.gated)());
    if approval_gated {
        return rsx! {
            div {
                class: if dangerous { "gate gate-display-locked relative outline-none border border-red/70 border-l-[3px] border-l-red rounded-[9px] bg-gate overflow-hidden px-3.5 py-2.5 text-[12px] text-fg-dim" } else { "gate gate-display-locked relative outline-none border border-yellow/70 border-l-[3px] border-l-yellow rounded-[9px] bg-gate overflow-hidden px-3.5 py-2.5 text-[12px] text-fg-dim" },
                "data-approval-gated": "yes",
                div { class: "flex items-center gap-2 text-yellow font-semibold text-[12px]",
                    span { "⚠" }
                    span { "Needs approval · open 1:1 Focus to review and answer" }
                }
            }
        };
    }
    let mut answer_key = answer.clone();
    let options_for_key = options.clone();
    let count = options.len();
    rsx! {
        div { class: if dangerous { "gate relative outline-none border border-gate-edge border-l-[3px] border-l-red rounded-[9px] bg-gate overflow-hidden" } else { "gate relative outline-none border border-gate-edge border-l-[3px] border-l-yellow rounded-[9px] bg-gate overflow-hidden" },
            "data-display-unscaled": "yes",
            "data-expired": if expired { "yes" } else { "no" },
            tabindex: "0",
            // Never steal focus on mount: a permission card arriving from any pane must not
            // blur an active composer (which stops voice dictation) or intercept Enter mid-typing.
            onkeydown: move |e| {
                if approval_gated {
                    return;
                }
                let k = e.key();
                match k {
                    Key::Character(c) if c.len() == 1 && ("1"..="9").contains(&c.as_str()) => {
                        let i = c.parse::<usize>().unwrap_or(1) - 1;
                        if i < count { chosen.set(i); }
                        e.prevent_default();
                    }
                    Key::Tab => {
                        e.prevent_default();
                        let n = count.max(1);
                        chosen.set(if e.modifiers().shift() { (chosen() + n - 1) % n } else { (chosen() + 1) % n });
                    }
                    Key::Enter => {
                        e.prevent_default();
                        let idx = chosen();
                        let is_reject = options_for_key
                            .get(idx)
                            .is_some_and(|o| matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways));
                        if !expired || is_reject {
                            answer_key(idx);
                        }
                    }
                    _ => {}
                }
            },
            div { class: "flex items-center gap-2.5 px-3.5 h-11 border-b border-gate-edge/60",
                span { class: "ki size-[22px] rounded-[5px] grid place-items-center text-[11px] font-bold bg-gate-key {tone}", "{letter}" }
                span { class: "text-fg-strong font-semibold text-[13px] shrink-0", "{agent} {verb}" }
                match file_of(&info) {
                    Some((path, line)) => rsx! {
                        span { class: "min-w-0 truncate",
                            FileLink { session_id: log.entry.read().session_id.0.to_string(), path, line, label: tgt.clone(),
                                class: "font-mono text-[12px] text-fg-soft", on_intent }
                        }
                    },
                    None => rsx! { span { class: "font-mono text-[12px] text-fg-soft truncate min-w-0", "{tgt}" } },
                }
                if let Some((a, r)) = n {
                    span { class: "text-green text-[11.5px]", "+{a}" }
                    span { class: "text-red text-[11.5px]", "−{r}" }
                }
                if let Some(bg) = &break_glass {
                    if bg.hard_block {
                        span { class: "gate-break-glass gate-hard-block ml-auto shrink-0 text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-red/80 bg-red/15 text-red",
                            "data-hard-block": "yes",
                            "data-break-glass": "{bg.category.title()}", "Blocked by OS file protection" }
                    } else {
                        span { class: "gate-break-glass ml-auto shrink-0 text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border border-red/80 bg-red/15 text-red",
                            "data-break-glass": "{bg.category.title()}", "Manual approval required · {bg.category.title()}" }
                    }
                } else if let Some(r) = &risk {
                    span { class: "gate-risk ml-auto shrink-0 text-[10.5px] font-semibold px-1.5 py-px rounded-[4px] border {risk_tone(r.risk)}",
                        "data-risk": "{risk_id(r.risk)}", "{r.badge()}" }
                }
                if gate_timer.server_timed {
                    span {
                        class: if risk.is_some() || break_glass.is_some() {
                            format!("gate-timer font-mono text-[11px] font-semibold px-1.5 py-0.5 rounded-[5px] shrink-0 {}", gate_timer.tone_cls)
                        } else {
                            format!("gate-timer ml-auto font-mono text-[11px] font-semibold px-1.5 py-0.5 rounded-[5px] shrink-0 {}", gate_timer.tone_cls)
                        },
                        "data-expired": if expired { "yes" } else { "no" },
                        "{gate_timer.text}"
                    }
                } else if mcp_bounded {
                    span { class: if risk.is_some() || break_glass.is_some() { "gate-timer flex items-center gap-1.5 text-yellow text-[11.5px] shrink-0" } else { "gate-timer ml-auto flex items-center gap-1.5 text-yellow text-[11.5px] shrink-0" },
                        span { class: "size-2 rounded-full bg-yellow" }
                        "{gate_timer.text}"
                    }
                } else {
                    span { class: if risk.is_some() || break_glass.is_some() { "gate-timer flex items-center gap-1.5 text-yellow text-[11.5px] shrink-0" } else { "gate-timer ml-auto flex items-center gap-1.5 text-yellow text-[11.5px] shrink-0" },
                        span { class: "size-2 rounded-full bg-yellow" }
                        "waiting on you · {waited}"
                    }
                }
            }
            if let Some(plan) = plan_text.clone() {
                // A plan to approve: the agent's own words, as it wrote them.
                {
                    let sid = log.entry.read().session_id.0.to_string();
                    let html = crate::markdown::to_html_linked(&plan, &super::md_linker(sid.clone()));
                    rsx! { div { class: "gate-plan md mx-3.5 my-2.5 max-h-80 overflow-auto text-fg text-[12.5px]", dangerous_inner_html: "{html}",
                        onclick: move |e| super::md_click(&e, &sid, &on_intent) } }
                }
            } else if !info.diffs.is_empty() {
                for (i, d) in info.diffs.iter().enumerate() {
                    {
                        let start = info.locations.first().and_then(|(_, l)| *l).unwrap_or(1) as usize;
                        rsx! { div { key: "{i}", DiffView { old: d.old.clone(), new: d.new.clone(), start_line: start.max(1) } } }
                    }
                }
            } else if let Some(cmd) = gate.command.clone() {
                div { class: "mx-3.5 my-2.5 bg-gate-deep border border-gate-edge rounded-md px-2.5 py-1.5 font-mono text-[12px] text-fg-strong",
                    span { class: "text-gate-dim", "$ " }
                    "{cmd}"
                }
            } else if let Some(i) = &info.raw_input {
                pre { class: "mx-3.5 my-2.5 bg-gate-deep border border-gate-edge rounded-md px-2.5 py-1.5 font-mono text-[11.5px] text-fg-soft whitespace-pre-wrap max-h-48 overflow-auto",
                    "{pretty(i)}"
                }
            }
            if let Some(bg) = &break_glass {
                div { class: "gate-break-glass-note mx-3.5 mb-2.5 px-2.5 py-2 rounded-md border border-red/50 bg-red/10 text-[12px] text-fg flex flex-col gap-1.5",
                    span { class: "font-semibold text-red", "{bg.reason}" }
                    span { class: "text-faint text-[11px]",
                        if bg.hard_block {
                            "Protected secret directories cannot be accessed from a sandboxed chat. OS file protection blocks this path at the kernel level."
                        } else if bg.host_exec {
                            "This action always requires manual approval and is never auto-allowed. Approving runs it once outside the OS sandbox."
                        } else {
                            "This action always requires manual approval — even when \"Accept all\" is on."
                        }
                    }
                    if bg.host_exec {
                        {
                            let bg_idx = options.iter().position(|o| o.option_id.0.as_ref() == wire::perms::BREAK_GLASS_ID).unwrap_or(0);
                            let mut answer_pw = answer.clone();
                            rsx! {
                                div { class: "flex items-center gap-2 pt-0.5",
                                    input {
                                        class: "gate-host-auth flex-1 min-w-0 h-7 px-2 rounded-md border border-line2 bg-bg text-fg text-[12px] placeholder:text-faint disabled:opacity-45 disabled:cursor-not-allowed",
                                        r#type: "password",
                                        autocomplete: "off",
                                        disabled: expired,
                                        "data-name": "host-exec-password",
                                        "data-no-dictation": "true",
                                        placeholder: if expired { "Approval expired" } else { "Host password (optional — only if sudo requires authentication)" },
                                        value: "{host_pw}",
                                        onclick: move |e| e.stop_propagation(),
                                        oninput: move |e| host_pw.set(e.value()),
                                        onkeydown: move |e| {
                                            e.stop_propagation();
                                            if e.key() == Key::Enter {
                                                e.prevent_default();
                                                if !expired {
                                                    answer_pw(bg_idx);
                                                }
                                            }
                                        },
                                    }
                                    span { class: "text-faint text-[10.5px] shrink-0", "One-time · never stored" }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(fg) = &folder_grant {
                {
                    let cur = fg_access();
                    let locked = fg.sandbox_active_in_process;
                    rsx! {
                        div {
                            class: "gate-folder-grant mx-3.5 mb-2.5 px-2.5 py-2 rounded-md border border-gate-edge bg-gate-deep/70 text-[12px] text-fg flex flex-col gap-2",
                            "data-sandbox-locked": if locked { "yes" } else { "no" },
                            if locked {
                                div { class: "gate-folder-grant-locked-note text-yellow text-[11.5px] font-medium",
                                    "OS file protection is locked for this running chat. Saving this folder exception requires restarting the chat to take effect."
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                span { class: "text-faint text-[11px] shrink-0", "Folder exception" }
                                input {
                                    class: "gate-folder-grant-path flex-1 min-w-[180px] h-7 px-2 rounded-md border border-line2 bg-bg text-fg font-mono text-[11.5px]",
                                    "data-name": "folder-grant-path",
                                    value: "{fg_path}",
                                    onclick: move |e| e.stop_propagation(),
                                    oninput: move |e| fg_path.set(e.value()),
                                    onkeydown: move |e| e.stop_propagation(),
                                }
                                div { class: "gate-rwx inline-flex items-center gap-1 shrink-0",
                                    button {
                                        r#type: "button",
                                        "data-perm": "r",
                                        "aria-pressed": "{cur.read}",
                                        title: "Read files and list folders",
                                        class: if cur.read { "h-6 px-1.5 rounded-[4px] border border-blue bg-blue/15 text-blue font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer" },
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            let mut a = *fg_access.peek();
                                            if !a.read || a.write || a.exec { a.read = !a.read; fg_access.set(a); }
                                        },
                                        "R"
                                    }
                                    button {
                                        r#type: "button",
                                        "data-perm": "w",
                                        "aria-pressed": "{cur.write}",
                                        title: "Create, modify, and delete files",
                                        class: if cur.write { "h-6 px-1.5 rounded-[4px] border border-blue bg-blue/15 text-blue font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer" },
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            let mut a = *fg_access.peek();
                                            if !a.write || a.read || a.exec { a.write = !a.write; fg_access.set(a); }
                                        },
                                        "W"
                                    }
                                    button {
                                        r#type: "button",
                                        "data-perm": "x",
                                        "aria-pressed": "{cur.exec}",
                                        title: "Execute programs or scripts inside this folder",
                                        class: if cur.exec { "h-6 px-1.5 rounded-[4px] border border-yellow bg-yellow/15 text-yellow font-mono text-[11px] font-semibold cursor-pointer" } else { "h-6 px-1.5 rounded-[4px] border border-line2 bg-bg text-faint font-mono text-[11px] cursor-pointer" },
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            let mut a = *fg_access.peek();
                                            if !a.exec || a.read || a.write { a.exec = !a.exec; fg_access.set(a); }
                                        },
                                        "X"
                                    }
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-1.5 text-[11px]",
                                span { class: "text-faint", "Scope:" }
                                button {
                                    r#type: "button",
                                    class: if !fg_global() { "px-2 py-0.5 rounded-[4px] border border-blue bg-blue/15 text-fg-strong cursor-pointer" } else { "px-2 py-0.5 rounded-[4px] border border-line2 text-faint cursor-pointer hover:text-fg" },
                                    onclick: move |e| { e.stop_propagation(); fg_global.set(false); },
                                    "Only for this project"
                                }
                                button {
                                    r#type: "button",
                                    class: if fg_global() { "px-2 py-0.5 rounded-[4px] border border-blue bg-blue/15 text-fg-strong cursor-pointer" } else { "px-2 py-0.5 rounded-[4px] border border-line2 text-faint cursor-pointer hover:text-fg" },
                                    onclick: move |e| { e.stop_propagation(); fg_global.set(true); },
                                    "Applies to all projects"
                                }
                            }
                        }
                    }
                }
            }
            if let Some(r) = risk.clone() {
                RiskParts { card: r, picks, show_chips: has_always, show_reason: break_glass.is_none() }
            }
            // A card judged by risk (`always-allow-by-risk`): as many buttons a row as fit at a readable width, so a narrow
            // pane stacks them instead of cutting a label to its first letter.
            div { class: if many { "flex flex-col gap-1.5 px-3.5 pt-3 pb-2 border-t border-gate-edge/60" } else if risk.is_some() { "gate-opts-fit grid grid-cols-[repeat(auto-fit,minmax(7.5rem,1fr))] gap-2 px-3.5 pt-3 pb-2 border-t border-gate-edge/60" } else { "grid grid-cols-4 gap-2 px-3.5 pt-3 pb-2 border-t border-gate-edge/60" },
                for (i, o) in options.iter().enumerate() {
                    {
                        let sel = chosen() == i;
                        let reject = matches!(o.kind, PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways);
                        let allow_disabled = expired && !reject;
                        let cls = if allow_disabled {
                            "gate-opt opacity-45 cursor-not-allowed"
                        } else if sel {
                            "gate-opt on"
                        } else if reject {
                            "gate-opt no"
                        } else {
                            "gate-opt"
                        };
                        let ours = pioneer && wire::perms::is_pioneer_option(&o.option_id.0);
                        let sub = match (&risk, o.option_id.0.as_ref()) {
                            (_, wire::perms::BREAK_GLASS_ID) => "runs once outside the OS sandbox".to_owned(),
                            (_, wire::perms::FOLDER_GRANT_ALLOW_ID) => "saves exception & allows now".to_owned(),
                            (_, wire::perms::FOLDER_GRANT_RESTART_ID) => "saves exception & restarts chat".to_owned(),
                            (_, wire::perms::FOLDER_GRANT_SAVE_DENY_ID) => "saves for next restart · denies now".to_owned(),
                            (Some(_), wire::perms::ALWAYS_ALLOW_ID) => "the rules below".to_owned(),
                            (Some(r), _) if r.risk.always_asks() && o.kind == PermissionOptionKind::AllowOnce => "just this once".to_owned(),
                            _ if pioneer => pioneer_sublabel(&o.option_id.0, o.kind, &gate, &info, &agent),
                            _ => sublabel(o.kind, &gate, &agent, &folder_name),
                        };
                        let mut answer = answer.clone();
                        rsx! {
                            button { key: "{o.option_id.0}", class: "{cls}",
                                "data-option": "{o.option_id.0}",
                                disabled: allow_disabled,
                                onclick: move |_| {
                                    if !allow_disabled {
                                        answer(i);
                                    }
                                },
                                span { class: if risk.is_some() { "flex flex-wrap items-center gap-x-2 gap-y-1 w-full" } else { "flex items-center gap-2 w-full" },
                                    span { class: "kbd", "{i + 1}" }
                                    span { class: if risk.is_some() { "font-semibold min-w-0" } else if pioneer { "font-semibold min-w-0 truncate" } else { "font-semibold" }, title: "{o.name}", "{o.name}" }
                                    if ours {
                                        span { class: "pioneer-mark ml-auto shrink-0 text-[10px] font-semibold px-1.5 rounded-[4px] border border-blue/60 text-blue", "Pioneer" }
                                    }
                                }
                                if !sub.is_empty() { span { class: if pioneer { "sub one-line" } else { "sub" }, title: "{sub}", "{sub}" } }
                            }
                        }
                    }
                }
            }
            // The agents and scope an Always allow is for.
            if has_always {
                div { class: "gate-mask flex flex-wrap items-center gap-x-3.5 gap-y-1.5 px-3.5 pb-2.5 text-[12px] text-fg-soft",
                    span { class: "text-gate-dim text-[11.5px]", "Scope" }
                    for (val, lbl) in [(0u8, "This Chat"), (1u8, "This Project"), (2u8, "All Projects")] {
                        button { key: "scope-{val}",
                            class: if grant_scope_choice() == val {
                                "gate-scope-chip h-5 px-2 rounded-full border border-blue bg-blue/15 text-blue text-[11px] font-medium cursor-pointer"
                            } else {
                                "gate-scope-chip h-5 px-2 rounded-full border border-line2 text-faint text-[11px] cursor-pointer hover:text-fg"
                            },
                            tabindex: "-1",
                            onclick: move |e| { e.stop_propagation(); grant_scope_choice.set(val); },
                            "{lbl}"
                        }
                    }
                    span { class: "w-px h-3.5 bg-gate-edge" }
                    span { class: "text-gate-dim text-[11.5px]", "Always allow for" }
                    for (id, label, me) in boxes.iter().cloned() {
                        {
                            let on = mask.read().all || mask.read().agents.contains(&id);
                            let this = this_agent.clone();
                            let key = id.0.clone();
                            rsx! {
                                button { key: "{key}", class: "gate-mask-agent inline-flex items-center gap-1.5 cursor-pointer hover:text-fg-strong",
                                    tabindex: "-1", "data-agent": "{key}", role: "checkbox", "aria-checked": "{on}",
                                    disabled: mask.read().all,
                                    onclick: move |e| { e.stop_propagation(); let m = crate::perms::toggle(&mask.peek(), Some(&id), &this); mask.set(m); },
                                    MaskBox { on }
                                    "{label}"
                                    if me { span { class: "text-gate-dim text-[11px]", "this agent" } }
                                }
                            }
                        }
                    }
                    span { class: "w-px h-3.5 bg-gate-edge" }
                    {
                        let on = mask.read().all;
                        let this = this_agent.clone();
                        rsx! {
                            button { class: "gate-mask-all inline-flex items-center gap-1.5 cursor-pointer hover:text-fg-strong",
                                tabindex: "-1", role: "checkbox", "aria-checked": "{on}",
                                onclick: move |e| { e.stop_propagation(); let m = crate::perms::toggle(&mask.peek(), None, &this); mask.set(m); },
                                MaskBox { on }
                                "all agents"
                            }
                        }
                    }
                }
            }
            div { class: "flex items-center gap-3 px-3.5 pb-2.5 text-gate-dim text-[11.5px]",
                span { span { class: "kbd", "1" } "–" span { class: "kbd", "{count}" } " choose" }
                span { span { class: "kbd", "Tab" } " move" }
                span { span { class: "kbd", "Enter" } " confirm" }
                span { class: "ml-auto", span { class: "kbd", "Esc Esc" } " stop all" }
            }
            if gate_timer.server_timed {
                if let Some(pct) = gate_timer.progress_pct {
                    div { class: "absolute left-0 right-0 bottom-0 h-[2.5px] bg-white/5",
                        span { class: "block h-full {gate_timer.progress_color}", style: "width: {pct}%" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DiffContent;

    fn edit(paths: &[&str]) -> ToolInfo {
        let mut t = ToolInfo::new("t".into());
        t.kind = ToolKind::Edit;
        t.diffs = paths.iter().map(|p| DiffContent { path: (*p).into(), old: Some("a\n".into()), new: "b\n".into() }).collect();
        t
    }

    #[test]
    fn a_card_over_several_files_names_each_once() {
        let t = edit(&["/f/a.py", "/f/b.json", "/f/a.py", "/f/c.md"]);
        assert_eq!(files_of(&t), vec!["/f/a.py", "/f/b.json", "/f/c.md"]);
        assert_eq!(target(&t), "3 files");
        assert_eq!(file_of(&t), None);
    }

    #[test]
    fn a_card_over_one_file_names_it_as_before() {
        let t = edit(&["/f/a.py", "/f/a.py"]);
        assert_eq!(target(&t), "/f/a.py");
        assert_eq!(file_of(&t), Some(("/f/a.py".into(), None)));
    }

    #[test]
    fn a_command_names_no_file() {
        let mut t = edit(&["/f/a.py", "/f/b.py"]);
        t.raw_input = Some(serde_json::json!({ "command": "sed -i s/a/b/ a.py b.py" }));
        assert!(files_of(&t).is_empty());
        assert_eq!(target(&t), "sed -i s/a/b/ a.py b.py");
    }

    /// Regression: PermissionGate must never
    /// steal focus on mount, which blurs active composers (killing voice dictation) and steals Enter.
    #[test]
    fn permission_gate_never_steals_focus_on_mount() {
        let src = include_str!("tool_card.rs");
        let start = src.find("pub fn PermissionGate(").expect("PermissionGate");
        let end = src[start..].find("\n#[cfg(test)]").map(|i| start + i).unwrap_or(src.len());
        let body = &src[start..end];
        assert!(!body.contains("set_focus(true)"), "PermissionGate must not call set_focus(true) on mount");
    }
}
