//! The branch half of a folder's pill: the branch menu and its questions.
//!
//! - Branches: the current one ticked, the rest newest first, each with how far it is behind and
//!   ahead of this one, merged or not, and the copy it is checked out in; a filter.
//! - Picking another: switched by the host. With uncommitted changes it asks first: bring them, put
//!   them aside on this branch (a stash, offered back on return), or cancel; when git won't bring them
//!   (they clash) only aside or cancel remain. While an agent works in the folder the host refuses:
//!   the question names it and offers Wait for it (the switch goes on when it stops) or a new copy
//!   on that branch instead. A branch already in a copy opens that copy.
//! - New branch from here, the changes put aside on this branch (Bring back), this repository's
//!   copies by the six rules (crate::copies), New worktree…, Compare with… and Show history (the Git
//!   view to the right).
//!
//! Every git write is the host's (`host::branches`), where the limits are enforced.

use std::collections::HashMap;

use dioxus::prelude::*;
use wire::{BranchMenu as Menu, CopyRow, GitRequest, NewCopy, RepoCopies, SessionState, SwitchDone};

use super::{BranchIcon, CopyIcon, chat_actions::CloseX, widgets::{GitCall, ask}};
use crate::copies::{self, Refusal};
use crate::model::ChatIntent;

/// Every repository's copies the page has been told of, keyed by the folder asked about;
/// `bump` asks every view holding them to ask again (a copy made, a branch switched).
#[derive(Clone, Copy)]
pub struct CopiesCtx {
    pub answers: Signal<HashMap<String, RepoCopies>>,
    pub bump: Signal<u32>,
}

impl CopiesCtx {
    pub fn again(mut self) {
        self.bump += 1;
    }
}

/// The menu keeps the keys (Escape closes it) after a row it held is gone: its filter takes focus again.
fn refocus() {
    use wasm_bindgen::JsCast;
    let el = web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(".branch-menu .branch-filter").ok().flatten());
    if let Some(h) = el.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = h.focus();
    }
}

/// The chats in a folder the person still has (not archived).
fn chats_in(sessions: &wire::Sessions, folder: &str) -> usize {
    sessions.sessions.iter().filter(|e| e.archived_at.is_none() && e.folder.path == folder).count()
}

/// A chat's agent is at work in it: mid-turn, waiting on you, or one of its agents still running.
fn busy(e: &wire::SessionEntry) -> bool {
    matches!(e.state, SessionState::Working | SessionState::WaitingOnYou) || e.others_working()
}

#[derive(Clone, PartialEq)]
enum Ask {
    /// Uncommitted changes: bring or put aside (`stash`), and git's words when it refused to bring them.
    Switch { branch: String, n: u32, stash: bool, clash: Option<String> },
    /// An agent works here.
    Busy { branch: String, agent: String, chat: String, session: String, waiting: bool },
    /// New worktree… (part 2).
    NewCopy,
    /// Merge… or Remove… a copy (part 3): its folder.
    Finish(String, super::finish::Finishing),
}

#[component]
pub fn BranchMenu(pane: String, folder: String, on_close: EventHandler<()>, on_changed: EventHandler<()>) -> Element {
    let call = use_context::<GitCall>();
    let ctx = use_context::<super::PaneCtx>();
    let on_intent = ctx.on_intent;
    let copies_ctx = try_use_context::<CopiesCtx>();
    let mut menu = use_signal(|| None::<Menu>);
    let mut err = use_signal(|| None::<String>);
    let mut note = use_signal(|| None::<String>);
    let mut filter = use_signal(String::new);
    let mut all = use_signal(|| false);
    let mut merged_open = use_signal(|| false);
    let mut new_name = use_signal(|| None::<String>);
    let mut comparing = use_signal(|| false);
    let mut asking = use_signal(|| None::<Ask>);
    let mut shown = use_signal(|| true);
    let mut reloads = use_signal(|| 0u32);
    {
        let call = call.clone();
        let folder = folder.clone();
        use_effect(move || {
            let _ = reloads();
            let call = call.clone();
            let folder = folder.clone();
            spawn(async move {
                match ask::<Menu>(&call, GitRequest::Branches { folder }).await {
                    Ok(m) => {
                        menu.set(Some(m));
                        err.set(None);
                    }
                    Err(e) => err.set(Some(e)),
                }
            });
        });
    }
    let changed = move || {
        on_changed.call(());
        if let Some(c) = copies_ctx {
            c.again();
        }
    };
    // A switch, as asked; its answer decides what comes next.
    let switch = {
        let call = call.clone();
        let folder = folder.clone();
        let pane = pane.clone();
        move |branch: String, carry: &'static str| {
            let call = call.clone();
            let folder = folder.clone();
            let pane = pane.clone();
            spawn(async move {
                match ask::<SwitchDone>(&call, GitRequest::Switch { folder, branch: branch.clone(), carry: carry.into() }).await {
                    Ok(done) => {
                        changed();
                        asking.set(None);
                        if done.waiting.is_empty() {
                            on_close.call(());
                        } else {
                            // Changes put aside on this branch wait: the menu stays, offering them back.
                            note.set(done.stashed.as_ref().map(|s| format!("Your changes are put aside on {s}.")));
                            shown.set(true);
                            reloads += 1;
                            refocus();
                        }
                    }
                    Err(e) => match copies::refusal(&e) {
                        Refusal::Uncommitted(n) => {
                            shown.set(false);
                            asking.set(Some(Ask::Switch { branch, n, stash: false, clash: None }));
                        }
                        Refusal::Clash(words) => {
                            let n = match asking.peek().clone() {
                                Some(Ask::Switch { n, .. }) => n,
                                _ => 0,
                            };
                            shown.set(false);
                            asking.set(Some(Ask::Switch { branch, n, stash: true, clash: Some(words) }));
                        }
                        Refusal::Working { agent, chat, session } => {
                            shown.set(false);
                            asking.set(Some(Ask::Busy { branch, agent, chat, session, waiting: false }));
                        }
                        Refusal::InCopy(path) => {
                            asking.set(None);
                            on_close.call(());
                            on_intent.call(ChatIntent::OpenCopy { pane, path, right: true });
                        }
                        r @ (Refusal::Other(_) | Refusal::Dirty(..) | Refusal::Conflict(_)) => {
                            asking.set(None);
                            shown.set(true);
                            err.set(Some(r.words()));
                        }
                    },
                }
            });
        }
    };
    let m = menu();
    let sessions = ctx.sessions.read().clone();
    let current = m.as_ref().and_then(|m| m.current.clone());
    let q = filter().trim().to_lowercase();
    let rows: Vec<wire::BranchRow> = m.as_ref().map(|m| m.branches.iter().filter(|b| q.is_empty() || b.name.to_lowercase().contains(&q)).cloned().collect()).unwrap_or_default();
    const FIRST: usize = 8;
    let more = if all() || !q.is_empty() { 0 } else { rows.len().saturating_sub(FIRST) };
    let rows_shown: Vec<wire::BranchRow> = if more > 0 { rows[..FIRST].to_vec() } else { rows.clone() };
    let repo_name = m.as_ref().map(|m| super::widgets::folder_name(&m.copies.root)).unwrap_or_default();
    let split = m.as_ref().map(|m| copies::split(&m.copies, |p| chats_in(&sessions, p) > 0)).unwrap_or_default();
    let n_copies = split.needs.len() + split.merged.len();
    let now = crate::clock::now_secs();
    let copy_row = |c: &CopyRow| {
        let (p1, p2) = (c.path.clone(), c.path.clone());
        let (pa, pb) = (pane.clone(), pane.clone());
        let chats = chats_in(&sessions, &c.path);
        let ba = copies::behind_ahead(c.behind, c.ahead);
        let branch = c.branch.clone().unwrap_or_else(|| "(detached)".into());
        let (p3, p4, p5) = (c.path.clone(), c.path.clone(), c.path.clone());
        let pc = pane.clone();
        let call_r = call.clone();
        let act = "copy-act h-[22px] px-2 rounded-md text-[11.5px] cursor-pointer text-fg-dim hover:text-fg hover:bg-raised";
        rsx! {
            div { key: "{c.path}", class: "menu-copy-row flex flex-col px-3 py-[5px] text-[12.5px] text-fg whitespace-nowrap hover:bg-raised",
                "data-copy": "{c.path}", "data-merged": if c.merged && c.uncommitted == 0 { "yes" } else { "no" },
              div { class: "flex items-center gap-2",
                span { class: "text-purple shrink-0", CopyIcon {} }
                span { class: "shrink min-w-0 truncate", title: "{c.name}", "{c.name}" }
                span { class: "text-faint text-[11.5px] truncate min-w-0", "{branch}" }
                span { class: "ml-auto shrink-0 flex items-center gap-2 text-[11.5px] text-faint",
                    if c.uncommitted > 0 { span { class: "text-yellow", "{c.uncommitted} uncommitted" } }
                    if !ba.is_empty() { span { class: "font-mono text-[11px] text-muted", "{ba}" } }
                    if c.merged && c.uncommitted == 0 { span { class: "h-[18px] px-[7px] rounded-full border border-line2 text-muted text-[10.5px] grid place-items-center", "merged" } }
                    if let Some(by) = &c.made_by { span { class: "copy-mark h-[18px] px-[7px] rounded-full border border-orange/40 text-orange text-[10.5px] grid place-items-center", "{by}" } }
                    if chats > 0 { span { if chats == 1 { "1 chat" } else { "{chats} chats" } } }
                    button { class: "menu-copy-open h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        title: "Show it here",
                        onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::OpenCopy { pane: pa.clone(), path: p1.clone(), right: false }) },
                        "Open"
                    }
                    button { class: "menu-copy-right h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        title: "Show it to the right",
                        onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::OpenCopy { pane: pb.clone(), path: p2.clone(), right: true }) },
                        "→"
                    }
                }
              }
                // Finishing it (part 3): all on this machine.
                div { class: "copy-actions flex items-center gap-0.5 pl-[22px] -ml-2 pt-[1px]",
                    button { class: "copy-review {act}", title: "Everything on its branch against the branch it came from",
                        onclick: move |_| super::finish::start_review(call_r.clone(), p3.clone(), pc.clone(), true, on_intent, on_close),
                        "Review changes"
                    }
                    button { class: "copy-merge {act}", title: "Merge its branch back, into the branch named in the dialog",
                        onclick: move |_| { shown.set(false); asking.set(Some(Ask::Finish(p4.clone(), super::finish::Finishing::Merge))) },
                        "Merge…"
                    }
                    button { class: "copy-remove {act}", title: "Remove its folder; never its uncommitted work",
                        onclick: move |_| { shown.set(false); asking.set(Some(Ask::Finish(p5.clone(), super::finish::Finishing::Remove))) },
                        "Remove…"
                    }
                }
            }
        }
    };
    let head = |label: String, right: String| rsx! {
        div { class: "flex px-3 pt-2 pb-[3px] text-faint text-[10.5px] font-bold tracking-[.1em] uppercase",
            "{label}"
            span { class: "ml-auto normal-case tracking-normal font-normal text-[11px]", "{right}" }
        }
    };
    let item = "flex items-center gap-[9px] px-3 py-[5px] text-[12.5px] whitespace-nowrap cursor-pointer hover:bg-raised";
    rsx! {
        if shown() {
            div { class: "fixed inset-0 z-30", onclick: move |_| on_close.call(()), oncontextmenu: move |e| { e.prevent_default(); on_close.call(()); } }
            super::chat_actions::MenuBox { class: "branch-menu absolute top-[40px] left-10 z-40 w-[540px] max-w-[calc(100vw-40px)] max-h-[calc(100vh-120px)] overflow-y-auto rounded-[10px] border border-line2 bg-card py-1.5 shadow-[0_14px_40px_rgba(0,0,0,.35)] cursor-default",
                onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { e.stop_propagation(); on_close.call(()) },
                div { class: "mx-2.5 mt-1 mb-1.5 flex items-center gap-2 h-[30px] px-2.5 rounded-[7px] border border-line2 bg-panel text-muted focus-within:border-blue",
                    svg { width: "13", height: "13", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", circle { cx: "7", cy: "7", r: "4" } path { d: "M10 10l3.5 3.5", stroke_linecap: "round" } }
                    input { class: "branch-filter flex-1 min-w-0 bg-transparent outline-none text-fg text-[12.5px] placeholder:text-faint",
                        placeholder: "Filter branches and copies", value: "{filter}",
                        onmounted: |e: MountedEvent| async move { let _ = e.set_focus(true).await; },
                        oninput: move |e| filter.set(e.value()),
                    }
                }
                if let Some(e) = err() {
                    div { class: "branch-error mx-3 my-1 rounded-[8px] border border-red/45 bg-red/10 px-3 py-2 text-red text-[12px]", "{e}" }
                }
                if let Some(n) = note() {
                    div { class: "branch-note mx-3 my-1 text-fg-dim text-[12px]", "{n}" }
                }
                if m.is_none() && err().is_none() {
                    div { class: "px-3 py-2 text-faint text-[12px]", "reading the branches…" }
                }
                if let Some(mm) = m.clone() {
                    {head("Branches".into(), current.clone().map(|c| format!("against {c}")).unwrap_or_default())}
                    if comparing() {
                        div { class: "px-3 pb-1 text-fg-dim text-[12px]", "Compare {current.clone().unwrap_or_default()} with:" }
                        for b in rows.iter().filter(|b| Some(&b.name) != current.as_ref()) {
                            {
                                let range = format!("{}...{}", current.clone().unwrap_or_else(|| "HEAD".into()), b.name);
                                let (pane, folder) = (pane.clone(), folder.clone());
                                rsx! {
                                    div { key: "cmp{b.name}", class: "compare-row {item} text-fg", "data-branch": "{b.name}",
                                        onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::OpenGitView { pane: pane.clone(), folder: folder.clone(), mode: Some(format!("compare:{range}")), right: true }) },
                                        span { class: "text-muted shrink-0", BranchIcon {} }
                                        span { class: "truncate min-w-0", title: "{b.name}", "{b.name}" }
                                    }
                                }
                            }
                        }
                        div { class: "{item} text-faint", onclick: move |_| comparing.set(false), "← Back to the branches" }
                    } else {
                        for b in rows_shown.iter() {
                            {
                                let is_cur = Some(&b.name) == current.as_ref();
                                let name = b.name.clone();
                                let copy = b.copy.clone();
                                let pane = pane.clone();
                                let switch = switch.clone();
                                let ba = copies::behind_ahead(b.behind, b.ahead);
                                let age = crate::clock::ago(b.at, now);
                                let copy_name = b.copy.as_ref().map(|p| super::widgets::folder_name(p));
                                rsx! {
                                    div { key: "{b.name}", class: if is_cur { "branch-row flex items-center gap-[9px] px-3 py-[5px] text-[12.5px] text-fg whitespace-nowrap bg-raised shadow-[inset_2px_0_0_var(--color-blue)]" } else { "branch-row {item} text-fg" },
                                        "data-branch": "{b.name}", "data-current": if is_cur { "yes" } else { "no" },
                                        "data-ahead": "{b.ahead}", "data-behind": "{b.behind}", "data-merged": if b.merged { "yes" } else { "no" },
                                        "data-copy": copy.clone().unwrap_or_default(),
                                        title: if is_cur { "This folder's branch".to_owned() } else if let Some(c) = &copy { format!("Checked out in {c}: opens that copy") } else { format!("Switch this folder to {}", b.name) },
                                        onclick: move |_| {
                                            if is_cur {
                                                return;
                                            }
                                            match &copy {
                                                // Git keeps a branch in one folder at a time: its copy opens instead.
                                                Some(p) => { on_close.call(()); on_intent.call(ChatIntent::OpenCopy { pane: pane.clone(), path: p.clone(), right: true }) }
                                                None => switch(name.clone(), "ask"),
                                            }
                                        },
                                        span { class: "w-3 text-green shrink-0", if is_cur { "✓" } }
                                        span { class: "text-muted shrink-0", BranchIcon {} }
                                        span { class: "truncate min-w-0", "{b.name}" }
                                        span { class: "ml-auto shrink-0 flex items-center gap-2 text-faint text-[11.5px]",
                                            if is_cur {
                                                if mm.uncommitted > 0 { span { class: "text-yellow", "{mm.uncommitted} uncommitted" } }
                                                span { "this folder" }
                                            } else {
                                                if b.merged { span { class: "h-[18px] px-[7px] rounded-full border border-line2 text-muted text-[10.5px] grid place-items-center", "merged" } }
                                                if let Some(cn) = copy_name { span { class: "text-purple", if b.copy_by.is_some() { "in a {b.copy_by.clone().unwrap_or_default()} copy" } else { "in {cn}" } } }
                                                if !ba.is_empty() { span { class: "font-mono text-[11px] text-muted", "{ba}" } }
                                                span { "{age}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if more > 0 {
                            div { class: "branch-more {item} text-faint", onclick: move |_| all.set(true), "… {more} more" }
                        }
                        if rows.is_empty() && !q.is_empty() {
                            div { class: "px-3 py-1.5 text-faint text-[12px]", "No branch matches" }
                        }
                        match new_name() {
                            None => rsx! {
                                div { class: "branch-new {item} text-blue", onclick: move |_| new_name.set(Some(String::new())),
                                    span { class: "w-3", "+" } "New branch from here…"
                                }
                            },
                            Some(v) => {
                                let call = call.clone();
                                let folder = folder.clone();
                                let create = move || {
                                    let name = new_name.peek().clone().unwrap_or_default();
                                    let call = call.clone();
                                    let folder = folder.clone();
                                    spawn(async move {
                                        match ask::<SwitchDone>(&call, GitRequest::NewBranch { folder, name }).await {
                                            Ok(_) => { changed(); on_close.call(()); }
                                            Err(e) => err.set(Some(copies::refusal(&e).words())),
                                        }
                                    });
                                };
                                let create2 = create.clone();
                                let create = create;
                                rsx! {
                                    div { class: "flex items-center gap-2 px-3 py-1.5",
                                        span { class: "text-blue w-3", "+" }
                                        input { class: "new-branch-name flex-1 min-w-0 h-7 px-2 rounded-md border border-line2 bg-panel font-mono text-[12px] text-fg outline-none focus:border-blue",
                                            placeholder: "name of the new branch, from {current.clone().unwrap_or_default()}", value: "{v}",
                                            onmounted: |e: MountedEvent| async move { let _ = e.set_focus(true).await; },
                                            oninput: move |e| new_name.set(Some(e.value())),
                                            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter { create2() },
                                        }
                                        button { class: "new-branch-create h-7 px-3 rounded-md bg-blue text-bg font-semibold text-[12px] cursor-pointer", onclick: move |_| create(), "Create" }
                                    }
                                }
                            }
                        }
                    }
                    // Changes put aside on this branch, offered back.
                    for s in mm.stashes.iter() {
                        {
                            let call = call.clone();
                            let folder = folder.clone();
                            let stash = s.stash.clone();
                            let age = crate::clock::ago(s.at, now);
                            rsx! {
                                div { key: "{s.stash}", class: "stash-row flex items-center gap-2 mx-2.5 my-1 px-3 py-2 rounded-[8px] border border-yellow/45 bg-yellow/10 text-yellow text-[12.5px]", "data-stash": "{s.stash}",
                                    span { class: "min-w-0 truncate", if s.files == 1 { "1 file put aside on {s.branch} · {age}" } else { "{s.files} files put aside on {s.branch} · {age}" } }
                                    button { class: "stash-back ml-auto shrink-0 h-6 px-2.5 rounded-md border border-yellow/50 text-yellow text-[12px] cursor-pointer hover:bg-yellow/10",
                                        onclick: move |_| {
                                            let call = call.clone();
                                            let folder = folder.clone();
                                            let stash = stash.clone();
                                            spawn(async move {
                                                match ask::<u32>(&call, GitRequest::BringBack { folder, stash }).await {
                                                    Ok(_) => { note.set(None); changed(); reloads += 1; refocus(); }
                                                    Err(e) => err.set(Some(e.strip_prefix("kept: ").map(|s| format!("Kept: {s}")).unwrap_or(e))),
                                                }
                                            });
                                        },
                                        "Bring back"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "h-px bg-line my-[5px]" }
                    div { class: "menu-copies", "data-root": "{mm.copies.root}",
                        {head(format!("Copies of {repo_name}"), if n_copies > 0 { n_copies.to_string() } else { String::new() })}
                        if n_copies == 0 {
                            div { class: "px-3 py-1 text-faint text-[12px]", "No copies yet" }
                        }
                        for c in split.needs.iter().filter(|c| q.is_empty() || c.name.to_lowercase().contains(&q) || c.branch.as_deref().unwrap_or("").to_lowercase().contains(&q)) { {copy_row(c)} }
                        if !split.merged.is_empty() {
                            div { class: "menu-copies-merged {item} text-muted", "data-root": "{mm.copies.root}",
                                onclick: move |_| merged_open.toggle(),
                                span { class: "w-3 text-faint", if merged_open() { "▾" } else { "▸" } }
                                "merged ({split.merged.len()})"
                            }
                            div { class: if merged_open() { "opacity-80" } else { "hidden" },
                                for c in split.merged.iter() { {copy_row(c)} }
                            }
                        }
                        div { class: "branch-new-copy {item} text-blue", onclick: move |_| { shown.set(false); asking.set(Some(Ask::NewCopy)); },
                            span { class: "w-3", "+" } "New worktree…"
                        }
                    }
                    div { class: "h-px bg-line my-[5px]" }
                    div { class: "branch-compare {item} text-fg", onclick: move |_| comparing.set(true),
                        span { class: "text-muted", BranchIcon {} } "Compare with…"
                    }
                    {
                        let (pane, folder) = (pane.clone(), folder.clone());
                        let cur = current.clone().unwrap_or_else(|| "HEAD".into());
                        rsx! {
                            div { class: "branch-history {item} text-fg",
                                onclick: move |_| { on_close.call(()); on_intent.call(ChatIntent::OpenGitView { pane: pane.clone(), folder: folder.clone(), mode: Some(format!("history:{cur}")), right: true }) },
                                span { class: "text-muted", BranchIcon {} } "Show history"
                            }
                        }
                    }
                }
            }
        }
        match asking() {
            Some(Ask::Switch { branch, n, stash, clash }) => {
                let switch = switch.clone();
                let b2 = branch.clone();
                let cur = current.clone().unwrap_or_else(|| "this branch".into());
                let folder_n = super::widgets::folder_name(&folder);
                let can_bring = clash.is_none();
                rsx! {
                    super::top_layer::TopLayer {
                        div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
                        div { "data-dialog": "switch-branch", "data-display-unscaled": "yes", class: "switch-dialog fixed left-1/2 top-[22%] -translate-x-1/2 z-40 w-[560px] max-w-[calc(100vw-40px)] rounded-[12px] border border-line2 bg-card p-[18px] flex flex-col gap-3 shadow-[0_18px_50px_rgba(0,0,0,.35)] outline-none",
                            tabindex: "0",
                            onmounted: super::chat_actions::focus_on_mount,
                            onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
                            div { class: "flex items-center gap-2",
                                div { class: "text-fg-strong font-semibold text-[14px]", "Switch {folder_n} to {branch}?" }
                                CloseX { on_close: move |_| on_close.call(()) }
                            }
                            div { class: "rounded-[8px] border border-yellow/45 bg-yellow/10 px-3 py-2 text-yellow text-[12.5px]",
                                if n == 1 { "This folder has 1 uncommitted change, untracked files included." } else { "This folder has {n} uncommitted changes, untracked files included." }
                            }
                            if let Some(words) = clash.clone() {
                                div { class: "switch-clash rounded-[8px] border border-red/45 bg-red/10 px-3 py-2 text-red text-[12px] flex flex-col gap-1",
                                    span { "Git can't bring them: they clash with {branch}'s files. Put them aside, or cancel." }
                                    span { class: "font-mono text-[11px] text-red/80 whitespace-pre-wrap max-h-[90px] overflow-y-auto", "{words}" }
                                }
                            }
                            div { class: if !stash && can_bring { "switch-bring flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-blue bg-raised cursor-pointer" } else if can_bring { "switch-bring flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-line2 cursor-pointer hover:border-blue/60" } else { "switch-bring flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-line2 opacity-40 cursor-not-allowed" },
                                "data-disabled": if can_bring { "no" } else { "yes" },
                                onclick: {
                                    let (b, c) = (branch.clone(), clash.clone());
                                    move |_| if c.is_none() { asking.set(Some(Ask::Switch { branch: b.clone(), n, stash: false, clash: None })) }
                                },
                                span { class: if !stash && can_bring { "mt-[2px] size-3.5 shrink-0 rounded-full border-[1.5px] border-blue bg-[radial-gradient(var(--color-blue)_40%,transparent_45%)]" } else { "mt-[2px] size-3.5 shrink-0 rounded-full border-[1.5px] border-faint" } }
                                div { class: "text-fg text-[12.5px]", "Bring them to {branch}"
                                    span { class: "block text-muted text-[11.5px]", "they stay in the folder and come with you" }
                                }
                            }
                            div { class: if stash { "switch-stash flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-blue bg-raised cursor-pointer" } else { "switch-stash flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-line2 cursor-pointer hover:border-blue/60" },
                                onclick: {
                                    let (b, c) = (branch.clone(), clash.clone());
                                    move |_| asking.set(Some(Ask::Switch { branch: b.clone(), n, stash: true, clash: c.clone() }))
                                },
                                span { class: if stash { "mt-[2px] size-3.5 shrink-0 rounded-full border-[1.5px] border-blue bg-[radial-gradient(var(--color-blue)_40%,transparent_45%)]" } else { "mt-[2px] size-3.5 shrink-0 rounded-full border-[1.5px] border-faint" } }
                                div { class: "text-fg text-[12.5px]", "Put them aside on {cur}"
                                    span { class: "block text-muted text-[11.5px]", "git calls this a stash: listed under {cur}, offered back when you return" }
                                }
                            }
                            div { class: "flex gap-2 justify-end",
                                button { class: "switch-cancel h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                                button { class: "switch-go h-7 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12.5px] cursor-pointer",
                                    onclick: move |_| switch(b2.clone(), if stash { "stash" } else { "bring" }),
                                    "Switch"
                                }
                            }
                        }
                    }
                }
            }
            Some(Ask::Busy { branch, agent, chat, session, waiting }) => rsx! {
                BusyAsk { pane: pane.clone(), folder: folder.clone(), branch, agent, chat, session, waiting,
                    on_wait: move |a: Ask| asking.set(Some(a)),
                    on_free: { let switch = switch.clone(); move |b: String| { let s = switch.clone(); s(b, "ask") } },
                    on_close: move |_| on_close.call(()),
                    on_changed: move |_| changed(),
                }
            },
            Some(Ask::NewCopy) => rsx! {
                NewCopyAsk { pane: pane.clone(), folder: folder.clone(), current: current.clone(), branches: m.as_ref().map(|m| m.branches.iter().map(|b| b.name.clone()).collect::<Vec<_>>()).unwrap_or_default(),
                    taken: m.as_ref().map(|m| m.copies.copies.iter().map(|c| c.path.clone()).collect::<Vec<_>>()).unwrap_or_default(),
                    root: m.as_ref().map(|m| m.copies.root.clone()).unwrap_or_default(),
                    on_close: move |_| on_close.call(()),
                    on_changed: move |_| changed(),
                }
            },
            Some(Ask::Finish(copy, how)) => {
                let (c2, p2) = (copy.clone(), pane.clone());
                rsx! {
                    if how == super::finish::Finishing::Merge {
                        super::finish::MergeAsk { key: "merge{copy}", copy: copy.clone(), pane: pane.clone(),
                            on_close: move |_| on_close.call(()),
                            on_changed: move |_| changed(),
                            on_remove: move |_| asking.set(Some(Ask::Finish(c2.clone(), super::finish::Finishing::Remove))),
                            on_intent,
                        }
                    } else {
                        super::finish::RemoveAsk { key: "remove{copy}", copy: copy.clone(), pane: p2.clone(),
                            on_close: move |_| on_close.call(()),
                            on_changed: move |_| changed(),
                            on_removed: move |_| {},
                            on_intent,
                        }
                    }
                }
            }
            None => rsx! {},
        }
    }
}

impl Refusal {
    /// The words for the person.
    pub fn words(&self) -> String {
        match self {
            Refusal::Working { agent, chat, .. } => format!("{agent} is working here ({chat})"),
            Refusal::Uncommitted(n) => format!("{n} uncommitted changes"),
            Refusal::Clash(w) => w.clone(),
            Refusal::InCopy(p) => format!("that branch is checked out in {p}"),
            Refusal::Dirty(n, f) => format!("{} has {n} uncommitted changes", super::widgets::folder_name(f)),
            Refusal::Conflict(files) => format!("it conflicts in {}", files.join(", ")),
            Refusal::Other(w) => w.clone(),
        }
    }
}

/// While an agent works in the folder: the switch is refused, naming it. Wait for it turns the
/// question into a bar (the page stays usable: the agent can be stopped or answered) and switches
/// when it is no longer at work; or a new copy on that branch instead.
#[component]
fn BusyAsk(pane: String, folder: String, branch: String, agent: String, chat: String, session: String, waiting: bool,
    on_wait: EventHandler<Ask>, on_free: EventHandler<String>, on_close: EventHandler<()>, on_changed: EventHandler<()>) -> Element {
    let ctx = use_context::<super::PaneCtx>();
    let call = use_context::<GitCall>();
    let on_intent = ctx.on_intent;
    let mut err = use_signal(|| None::<String>);
    let mut fired = use_signal(|| false);
    // Waiting: when no chat in the folder is at work any more, the switch goes on (once).
    {
        let (folder, branch) = (folder.clone(), branch.clone());
        use_effect(use_reactive!(|waiting| {
            let s = ctx.sessions.read();
            if !waiting || *fired.peek() {
                return;
            }
            let at_work = s.sessions.iter().any(|e| e.folder.path == folder && busy(e));
            if !at_work {
                fired.set(true);
                on_free.call(branch.clone());
            }
        }));
    }
    let folder_n = super::widgets::folder_name(&folder);
    if waiting {
        return rsx! {
            super::top_layer::TopLayer {
                div { "data-dialog": "switch-busy", "data-display-unscaled": "yes", class: "busy-bar fixed left-1/2 top-[64px] -translate-x-1/2 z-40 flex items-center gap-2.5 h-10 pl-3.5 pr-1.5 rounded-[10px] border border-line2 bg-card shadow-[0_14px_40px_rgba(0,0,0,.35)] text-[12.5px] text-fg whitespace-nowrap",
                    span { class: "busy-waiting work-ring-host inline-flex items-center gap-2",
                        super::WorkRing { colour: "var(--color-blue)".to_owned() }
                        "Waiting for {agent} to finish in {folder_n}, then switching to {branch}"
                    }
                    CloseX { on_close: move |_| on_close.call(()), show_key: false }
                }
            }
        };
    }
    let (b1, b2) = (branch.clone(), branch.clone());
    let ask_wait = Ask::Busy { branch: branch.clone(), agent: agent.clone(), chat: chat.clone(), session: session.clone(), waiting: true };
    rsx! {
        super::top_layer::TopLayer {
            div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
            div { "data-dialog": "switch-busy", "data-display-unscaled": "yes", class: "busy-dialog fixed left-1/2 top-[22%] -translate-x-1/2 z-40 w-[560px] max-w-[calc(100vw-40px)] rounded-[12px] border border-line2 bg-card p-[18px] flex flex-col gap-3 shadow-[0_18px_50px_rgba(0,0,0,.35)] outline-none",
                tabindex: "0",
                onmounted: super::chat_actions::focus_on_mount,
                onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
                div { class: "flex items-center gap-2",
                    div { class: "busy-agent text-fg-strong font-semibold text-[14px]", "{agent} is working in {folder_n}" }
                    CloseX { on_close: move |_| on_close.call(()) }
                }
                div { class: "rounded-[8px] border border-red/45 bg-red/10 px-3 py-2 text-red text-[12.5px]",
                    "Switching its branch now would change the files under it mid-turn"
                    if !chat.is_empty() { " (" span { class: "text-fg", "{chat}" } ")" }
                    "."
                }
                if let Some(e) = err() { div { class: "text-red text-[12px]", "{e}" } }
                div { class: "flex gap-2 justify-end",
                    button { class: "busy-cancel h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    button { class: "busy-wait h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer", onclick: move |_| on_wait.call(ask_wait.clone()), "Wait for it" }
                    button { class: "busy-copy h-7 px-3 rounded-[7px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                        onclick: move |_| {
                            let (call, folder, branch, pane) = (call.clone(), folder.clone(), b1.clone(), pane.clone());
                            spawn(async move {
                                match ask::<NewCopy>(&call, GitRequest::NewCopy { folder, branch, from: None, existing: true }).await {
                                    Ok(c) => {
                                        on_changed.call(());
                                        on_close.call(());
                                        on_intent.call(ChatIntent::OpenGitView { pane, folder: c.path, mode: None, right: true });
                                    }
                                    Err(e) => match copies::refusal(&e) {
                                        Refusal::InCopy(p) => { on_close.call(()); on_intent.call(ChatIntent::OpenCopy { pane, path: p, right: true }) }
                                        r => err.set(Some(r.words())),
                                    },
                                }
                            });
                        },
                        "New worktree on {b2} instead"
                    }
                }
            }
        }
    }
}

/// A new copy's fields: its branch name (empty until typed), the branch it starts
/// from (this folder's by default), and where its folder will go.
#[component]
pub fn CopyFields(root: String, branches: Vec<String>, from: Signal<String>, name: Signal<String>, taken: Vec<String>) -> Element {
    let mut from = from;
    let mut name = name;
    let to = if name().trim().is_empty() { String::new() } else { copies::copy_path(&root, &name(), &taken) };
    rsx! {
        div { class: "copy-fields grid grid-cols-[64px_1fr_auto_auto] items-center gap-x-3 gap-y-2 text-[12.5px]",
            span { class: "text-muted text-right", "branch" }
            input { class: "copy-branch h-[30px] px-2.5 rounded-[7px] border border-line2 bg-bg font-mono text-[12px] text-fg outline-none focus:border-blue",
                placeholder: "feature/what-it-is-for", value: "{name}",
                onmounted: |e: MountedEvent| async move { let _ = e.set_focus(true).await; },
                oninput: move |e| name.set(e.value()),
                onclick: move |e| e.stop_propagation(),
            }
            span { class: "text-muted", "from" }
            select { class: "copy-from h-[30px] px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                value: "{from}",
                onchange: move |e| from.set(e.value()),
                onclick: move |e| e.stop_propagation(),
                for b in branches.iter() {
                    option { key: "{b}", value: "{b}", selected: *b == from(), "{b}" }
                }
            }
            span { class: "text-muted text-right", "folder" }
            div { class: "copy-folder col-span-3 h-[30px] px-2.5 rounded-[7px] border border-line bg-panel font-mono text-[11.5px] text-faint flex items-center truncate",
                if to.is_empty() { "next to the repository, named after the branch" } else { "{to}" }
            }
        }
    }
}

/// New worktree… from the branch menu: a new branch in a new copy beside the repository, then its
/// Git view to the right.
#[component]
fn NewCopyAsk(pane: String, folder: String, current: Option<String>, branches: Vec<String>, taken: Vec<String>, root: String,
    on_close: EventHandler<()>, on_changed: EventHandler<()>) -> Element {
    let call = use_context::<GitCall>();
    let on_intent = use_context::<super::PaneCtx>().on_intent;
    let from = use_signal(|| current.clone().unwrap_or_default());
    let name = use_signal(String::new);
    let mut err = use_signal(|| None::<String>);
    let repo = super::widgets::folder_name(&root);
    rsx! {
        super::top_layer::TopLayer {
            div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
            div { "data-dialog": "new-copy", "data-display-unscaled": "yes", class: "new-copy-dialog fixed left-1/2 top-[22%] -translate-x-1/2 z-40 w-[600px] max-w-[calc(100vw-40px)] rounded-[12px] border border-line2 bg-card p-[18px] flex flex-col gap-3 shadow-[0_18px_50px_rgba(0,0,0,.35)]",
                onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
                div { class: "flex items-center gap-2",
                    span { class: "text-purple", CopyIcon { size: 15 } }
                    div { class: "text-fg-strong font-semibold text-[14px]", "New worktree of {repo}" }
                    CloseX { on_close: move |_| on_close.call(()) }
                }
                div { class: "text-muted text-[12px]", "Its own branch and its own copy of the files; this folder is untouched." }
                CopyFields { root: root.clone(), branches: branches.clone(), from, name, taken: taken.clone() }
                if let Some(e) = err() { div { class: "copy-error text-red text-[12px]", "{e}" } }
                div { class: "flex gap-2 justify-end",
                    button { class: "h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer", onclick: move |_| on_close.call(()), "Cancel" }
                    button { class: "copy-create h-7 px-3 rounded-[7px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                        onclick: move |_| {
                            let (call, folder, pane) = (call.clone(), folder.clone(), pane.clone());
                            let (branch, from) = (name.peek().trim().to_owned(), from.peek().clone());
                            spawn(async move {
                                match ask::<NewCopy>(&call, GitRequest::NewCopy { folder, branch, from: Some(from).filter(|f| !f.is_empty()), existing: false }).await {
                                    Ok(c) => {
                                        on_changed.call(());
                                        on_close.call(());
                                        on_intent.call(ChatIntent::OpenGitView { pane, folder: c.path, mode: None, right: true });
                                    }
                                    Err(e) => err.set(Some(copies::refusal(&e).words())),
                                }
                            });
                        },
                        "Make the worktree"
                    }
                }
            }
        }
    }
}
