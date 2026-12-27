//! Finishing a copy, all on this machine: no GitHub, no push, no pull
//! request. From a copy's row in the branch menu and from its Git view:
//!
//! - **Review changes**: the copy's Git view on everything on its branch against the branch it came
//!   from (the main folder's when git doesn't say; the view offers the others).
//! - **Merge…**: into the branch named in the dialog (where it came from, asked when git doesn't
//!   record it), in the folder where that branch is checked out, only when that folder is clean and
//!   no agent works there; a conflict is stopped and undone, and said.
//! - **Remove…**: refused while an agent works there or while it holds uncommitted files; an
//!   unmerged branch is kept; the branch-delete tick only once merged; the largest ignored folders
//!   named; its chats stay in the list, marked "worktree removed".
//!
//! Every check and every write is the host's (`host::branches`); the page only shows and asks.

use dioxus::prelude::*;
use wire::{FinishInfo, GitRequest, MergeDone, RemoveDone};

use super::{BranchIcon, CopyIcon, chat_actions::CloseX, widgets::{GitCall, ask, folder_name, size_words}};
use crate::copies::{self, Refusal, count_words};
use crate::model::ChatIntent;

/// Which dialog is open for a copy.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Finishing {
    Merge,
    Remove,
}

/// The agent named in the host's `working:` words: "builder is working in it (New session)".
fn working_words(w: &str, place: &str) -> String {
    match copies::refusal(w) {
        Refusal::Working { agent, chat, .. } if !chat.is_empty() => format!("{agent} is working {place} ({chat})"),
        Refusal::Working { agent, .. } => format!("{agent} is working {place}"),
        r => r.words(),
    }
}

/// Review changes: the copy's Git view on its branch against the branch it came from, else the main
/// folder's branch. `on_done` after (a menu closes then, not before: its task would go with it).
pub fn start_review(call: GitCall, copy: String, pane: String, right: bool, on_intent: EventHandler<ChatIntent>, on_done: EventHandler<()>) {
    spawn(async move {
        let into = match ask::<FinishInfo>(&call, GitRequest::Finish { folder: copy.clone(), into: None, sizes: false }).await {
            Ok(i) => i.into.or(i.root_branch).or_else(|| i.branches.first().cloned()).unwrap_or_default(),
            Err(_) => String::new(),
        };
        on_intent.call(ChatIntent::OpenGitView { pane, folder: copy, mode: Some(format!("review:{into}")), right });
        on_done.call(());
    });
}

/// The three actions, as small buttons (the Git view's status column).
#[component]
pub fn FinishButtons(on_review: EventHandler<()>, on_merge: EventHandler<()>, on_remove: EventHandler<()>) -> Element {
    let b = "h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer hover:border-blue whitespace-nowrap";
    rsx! {
        div { class: "git-finish flex flex-wrap items-center gap-1.5 pb-2",
            button { class: "finish-review {b}", title: "Everything on this branch against the branch it came from", onclick: move |_| on_review.call(()), "Review changes" }
            button { class: "finish-merge {b}", title: "Merge this branch back, into the branch named in the dialog", onclick: move |_| on_merge.call(()), "Merge…" }
            button { class: "finish-remove {b} hover:border-red", title: "Remove this worktree's folder; never its uncommitted work", onclick: move |_| on_remove.call(()), "Remove…" }
        }
    }
}

const DIALOG: &str = "fixed left-1/2 top-[18%] -translate-x-1/2 z-40 w-[560px] max-w-[calc(100vw-40px)] rounded-[12px] border border-line2 bg-card p-[18px] flex flex-col gap-3 shadow-[0_18px_50px_rgba(0,0,0,.35)] outline-none";
const WARN: &str = "rounded-[8px] border border-yellow/45 bg-yellow/10 px-3 py-2 text-yellow text-[12.5px]";
const BAD: &str = "rounded-[8px] border border-red/45 bg-red/10 px-3 py-2 text-red text-[12.5px]";
const GOOD: &str = "rounded-[8px] border border-green/40 bg-green/10 px-3 py-2 text-green text-[12.5px]";
const BTN: &str = "h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60";
const GO: &str = "h-7 px-3 rounded-[7px] bg-blue text-accent-ink font-semibold text-[12.5px] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed";

#[derive(Clone, PartialEq)]
enum MergePhase {
    Ready,
    Merging,
    Done(MergeDone),
    Conflict(Vec<String>),
    Failed(String),
}

/// Merge…: the branch named, where it goes (asked when git doesn't record where it came from), how
/// many commits, in which folder; and what stops it, said before the button is pressed.
#[component]
pub fn MergeAsk(copy: String, pane: String, on_close: EventHandler<()>, on_changed: EventHandler<()>, on_remove: EventHandler<()>, on_intent: EventHandler<ChatIntent>) -> Element {
    let call = use_context::<GitCall>();
    let mut info = use_signal(|| None::<FinishInfo>);
    let mut err = use_signal(|| None::<String>);
    // The branch it goes into: "" until chosen (or read from git's record).
    let mut into = use_signal(|| None::<String>);
    let mut phase = use_signal(|| MergePhase::Ready);
    {
        let call = call.clone();
        let copy = copy.clone();
        use_effect(move || {
            let asked = into();
            let (call, copy) = (call.clone(), copy.clone());
            spawn(async move {
                let want = asked.clone().filter(|s| !s.is_empty());
                match ask::<FinishInfo>(&call, GitRequest::Finish { folder: copy, into: want, sizes: false }).await {
                    Ok(i) => {
                        if asked.is_none() {
                            into.set(Some(i.into.clone().unwrap_or_default()));
                        }
                        info.set(Some(i));
                        err.set(None);
                    }
                    Err(e) => err.set(Some(e)),
                }
            });
        });
    }
    let i = info();
    let chosen = into().unwrap_or_default();
    // Ready once the answer read is about the branch shown.
    let ready = i.as_ref().is_some_and(|i| i.into.clone().unwrap_or_default() == chosen);
    let name = folder_name(&copy);
    let branch = i.as_ref().and_then(|i| i.branch.clone()).unwrap_or_else(|| name.clone());
    let repo = i.as_ref().map(|i| folder_name(&i.root)).unwrap_or_default();
    let at_name = i.as_ref().and_then(|i| i.into_folder.as_deref().map(folder_name));
    // What stops it, in the order the person would fix it.
    let mut blocked: Vec<String> = vec![];
    if let Some(i) = i.as_ref().filter(|_| ready && !chosen.is_empty()) {
        match &i.into_folder {
            None => blocked.push(format!("{chosen} is not checked out in any folder: switch {repo} to it first.")),
            Some(f) => {
                if let Some(w) = &i.into_working {
                    blocked.push(format!("{}. Merging needs a clean folder and no agent working there: wait for it to finish.", working_words(w, &format!("in {}", folder_name(f)))));
                }
                if i.into_uncommitted > 0 {
                    blocked.push(format!(
                        "{} has {} uncommitted {}. Merging needs a clean folder and no agent working there: commit or stash them first.",
                        folder_name(f),
                        i.into_uncommitted,
                        if i.into_uncommitted == 1 { "change" } else { "changes" }
                    ));
                }
            }
        }
    }
    let nothing = ready && !chosen.is_empty() && i.as_ref().is_some_and(|i| i.commits == 0);
    let can = ready && !chosen.is_empty() && blocked.is_empty() && !nothing && phase() == MergePhase::Ready && i.as_ref().is_some_and(|i| i.branch.is_some());
    let go = {
        let (call, copy, chosen) = (call.clone(), copy.clone(), chosen.clone());
        move |_| {
            let (call, copy, to) = (call.clone(), copy.clone(), chosen.clone());
            phase.set(MergePhase::Merging);
            spawn(async move {
                match ask::<MergeDone>(&call, GitRequest::Merge { folder: copy, into: to }).await {
                    Ok(d) => {
                        phase.set(MergePhase::Done(d));
                        on_changed.call(());
                    }
                    Err(e) => match copies::refusal(&e) {
                        Refusal::Conflict(files) => phase.set(MergePhase::Conflict(files)),
                        Refusal::Dirty(n, f) => phase.set(MergePhase::Failed(format!("{} has {n} uncommitted changes now: nothing was merged.", folder_name(&f)))),
                        r => phase.set(MergePhase::Failed(r.words())),
                    },
                }
            });
        }
    };
    let open_git = {
        let pane = pane.clone();
        let at = i.as_ref().and_then(|i| i.into_folder.clone()).unwrap_or_else(|| i.as_ref().map(|i| i.root.clone()).unwrap_or_default());
        move |_| {
            on_close.call(());
            on_intent.call(ChatIntent::OpenGitView { pane: pane.clone(), folder: at.clone(), mode: None, right: true });
        }
    };
    let ph = phase();
    rsx! {
        super::top_layer::TopLayer {
            div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
            div { "data-dialog": "merge-copy", "data-display-unscaled": "yes", "data-state": if ready { "ready" } else { "reading" }, "data-copy": "{copy}",
                class: "merge-dialog {DIALOG}", tabindex: "0",
                onmounted: super::chat_actions::focus_on_mount,
                onclick: move |e| e.stop_propagation(),
                onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
                div { class: "flex items-center gap-2",
                    span { class: "text-purple", CopyIcon { size: 15 } }
                    div { class: "text-fg-strong font-semibold text-[14px] truncate min-w-0", "Merge {branch}" }
                    CloseX { on_close: move |_| on_close.call(()) }
                }
                if let Some(e) = err() { div { class: "merge-error {BAD}", "{e}" } }
                if let Some(i) = i.clone() {
                    div { class: "grid grid-cols-[48px_1fr] items-center gap-x-3 gap-y-2 text-[12.5px]",
                        span { class: "text-muted", "into" }
                        select { class: "merge-into h-[30px] max-w-[300px] px-2 rounded-[7px] border border-line2 bg-bg text-fg text-[12.5px] outline-none focus:border-blue",
                            disabled: !matches!(ph, MergePhase::Ready),
                            value: "{chosen}",
                            onchange: move |e| into.set(Some(e.value())),
                            if chosen.is_empty() { option { value: "", selected: true, disabled: true, "choose a branch…" } }
                            for b in i.branches.iter() {
                                option { key: "{b}", value: "{b}", selected: *b == chosen, "{b}" }
                            }
                        }
                    }
                    if i.came_from.is_none() {
                        div { class: "merge-ask text-fg-dim text-[12px]",
                            "Git doesn't record which branch {branch} was made from: choose the branch it goes into."
                        }
                    }
                    if ready && !chosen.is_empty() {
                        div { class: "merge-commits text-muted text-[12px] flex items-center gap-1.5",
                            span { class: "text-faint", BranchIcon { size: 12 } }
                            if nothing {
                                "Nothing to merge: {branch} is already in {chosen}."
                            } else if let Some(at) = at_name.clone() {
                                "{count_words(i.commits, \"commit\")}, in {at}'s folder"
                            } else {
                                "{count_words(i.commits, \"commit\")}"
                            }
                        }
                    }
                    if !blocked.is_empty() {
                        div { class: "merge-blocked {WARN} flex flex-col gap-1",
                            for b in blocked.iter() { span { "{b}" } }
                        }
                    }
                    if i.uncommitted > 0 && matches!(ph, MergePhase::Ready) {
                        div { class: "merge-copy-uncommitted text-faint text-[12px]",
                            {format!("This worktree has {} uncommitted {}: only its commits are merged.", i.uncommitted, if i.uncommitted == 1 { "change" } else { "changes" })}
                        }
                    }
                    match ph.clone() {
                        MergePhase::Done(d) => rsx! {
                            div { class: "merge-done {GOOD}",
                                "Merged {d.branch} into {d.into} in {folder_name(&d.folder)}'s folder: {count_words(d.commits, \"commit\")}"
                                if d.fast_forward { ", moved forward" }
                                "."
                            }
                        },
                        MergePhase::Conflict(files) => rsx! {
                            div { class: "merge-conflict {BAD} flex flex-col gap-1",
                                span { "Merging stopped: {count_words(files.len() as u32, \"file\")} conflict, so it was undone. {at_name.clone().unwrap_or_default()} is as it was." }
                                span { class: "font-mono text-[11.5px] text-red/80 whitespace-pre-wrap max-h-[90px] overflow-y-auto", {files.join("\n")} }
                            }
                        },
                        MergePhase::Failed(w) => rsx! { div { class: "merge-failed {BAD}", "{w}" } },
                        _ => rsx! {},
                    }
                } else if err().is_none() {
                    div { class: "text-faint text-[12px]", "reading the worktree…" }
                }
                div { class: "flex gap-2 justify-end",
                    match ph {
                        MergePhase::Done(_) => rsx! {
                            button { class: "merge-close {BTN}", onclick: move |_| on_close.call(()), "Close" }
                            button { class: "merge-then-remove {GO}", onclick: move |_| on_remove.call(()), "Remove the worktree…" }
                        },
                        MergePhase::Conflict(_) | MergePhase::Failed(_) => rsx! {
                            button { class: "merge-close {BTN}", onclick: move |_| on_close.call(()), "Close" }
                            button { class: "merge-open-git {GO}", onclick: open_git, "Open Git" }
                        },
                        _ => rsx! {
                            button { class: "merge-cancel {BTN}", onclick: move |_| on_close.call(()), "Cancel" }
                            button { class: "merge-open-git {BTN}", onclick: open_git, "Open Git" }
                            button { class: "merge-go {GO}", disabled: !can,
                                onclick: go,
                                if phase() == MergePhase::Merging { "Merging…" } else { "Merge" }
                            }
                        },
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
enum RemovePhase {
    Ready,
    Removing,
    Done(RemoveDone),
    Failed(String),
}

/// Remove…: what goes (its size, the largest ignored folders), what stays (an unmerged branch, its
/// chats), and the branch-delete tick once merged; or why it can't go yet.
#[component]
pub fn RemoveAsk(copy: String, pane: String, on_close: EventHandler<()>, on_changed: EventHandler<()>, on_removed: EventHandler<RemoveDone>, on_intent: EventHandler<ChatIntent>) -> Element {
    let call = use_context::<GitCall>();
    let sessions = try_use_context::<super::PaneCtx>().map(|c| c.sessions);
    let mut info = use_signal(|| None::<FinishInfo>);
    let mut sizes = use_signal(|| None::<FinishInfo>);
    let mut err = use_signal(|| None::<String>);
    let mut tick = use_signal(|| false);
    let mut phase = use_signal(|| RemovePhase::Ready);
    {
        let call = call.clone();
        let copy = copy.clone();
        use_hook(move || {
            spawn(async move {
                // Where it would be merged: where it came from, else the main folder's branch.
                let first = ask::<FinishInfo>(&call, GitRequest::Finish { folder: copy.clone(), into: None, sizes: false }).await;
                let got = match first {
                    Ok(i) if i.into.is_none() && i.root_branch.is_some() && i.root_branch != i.branch => {
                        ask::<FinishInfo>(&call, GitRequest::Finish { folder: copy.clone(), into: i.root_branch.clone(), sizes: false }).await
                    }
                    r => r,
                };
                match got {
                    Ok(i) => {
                        let into = i.into.clone();
                        info.set(Some(i));
                        // Then the sizes, which take longer on a big folder.
                        if let Ok(s) = ask::<FinishInfo>(&call, GitRequest::Finish { folder: copy, into, sizes: true }).await {
                            sizes.set(Some(s));
                        }
                    }
                    Err(e) => err.set(Some(e)),
                }
            });
        });
    }
    let i = info();
    let name = folder_name(&copy);
    let chats = sessions.map(|s| s.read().sessions.iter().filter(|e| e.archived_at.is_none() && e.folder.path == copy).count()).unwrap_or(0);
    let refused = i.as_ref().is_some_and(|i| i.uncommitted > 0 || i.working.is_some());
    let go = {
        let (call, copy) = (call.clone(), copy.clone());
        let into = i.as_ref().and_then(|i| i.into.clone());
        move |_| {
            let (call, copy, into) = (call.clone(), copy.clone(), into.clone());
            let delete_branch = *tick.peek();
            phase.set(RemovePhase::Removing);
            spawn(async move {
                match ask::<RemoveDone>(&call, GitRequest::RemoveCopy { folder: copy, delete_branch, into }).await {
                    Ok(d) => {
                        phase.set(RemovePhase::Done(d.clone()));
                        on_changed.call(());
                        on_removed.call(d);
                    }
                    Err(e) => phase.set(RemovePhase::Failed(match copies::refusal(&e) {
                        Refusal::Uncommitted(n) => format!("It has {} with uncommitted changes now: nothing was removed.", count_words(n, "file")),
                        Refusal::Working { .. } => format!("{}: nothing was removed.", working_words(&e, "in it")),
                        r => r.words(),
                    })),
                }
            });
        }
    };
    let open_git = {
        let (pane, copy) = (pane.clone(), copy.clone());
        move |_| {
            on_close.call(());
            on_intent.call(ChatIntent::OpenGitView { pane: pane.clone(), folder: copy.clone(), mode: None, right: true });
        }
    };
    let ph = phase();
    let s = sizes();
    rsx! {
        super::top_layer::TopLayer {
            div { class: "fixed inset-0 z-30 bg-bg/40", onclick: move |_| on_close.call(()) }
            div { "data-dialog": "remove-copy", "data-display-unscaled": "yes", "data-state": if i.is_some() { "ready" } else { "reading" }, "data-copy": "{copy}",
                class: "remove-dialog {DIALOG}", tabindex: "0",
                onmounted: super::chat_actions::focus_on_mount,
                onclick: move |e| e.stop_propagation(),
                onkeydown: move |e: KeyboardEvent| { e.stop_propagation(); if e.key() == Key::Escape { on_close.call(()) } },
                div { class: if refused { "remove-refused flex items-center gap-2" } else { "flex items-center gap-2" },
                    span { class: "text-purple", CopyIcon { size: 15 } }
                    div { class: "text-fg-strong font-semibold text-[14px] truncate min-w-0",
                        if matches!(ph, RemovePhase::Done(_)) { "Removed the {name} worktree" } else if refused { "{name} can't be removed yet" } else { "Remove the {name} worktree?" }
                    }
                    CloseX { on_close: move |_| on_close.call(()) }
                }
                if let Some(e) = err() { div { class: "remove-error {BAD}", "{e}" } }
                if let Some(i) = i.clone() {
                    {
                        let branch = i.branch.clone();
                        let into = i.into.clone().unwrap_or_else(|| "its branch".into());
                        let unmerged = branch.is_some() && !i.merged && i.commits > 0;
                        match ph.clone() {
                            RemovePhase::Done(d) => rsx! {
                                div { class: "remove-done {GOOD}",
                                    "Its folder is gone."
                                    match (&d.branch, d.branch_deleted, &d.branch_kept) {
                                        (Some(b), true, _) => rsx! { " The branch {b} is deleted." },
                                        (Some(b), false, Some(why)) => rsx! { " The branch {b} is kept: {why}" },
                                        (Some(b), false, None) => rsx! { " The branch {b} is kept." },
                                        _ => rsx! {},
                                    }
                                }
                                if chats > 0 { div { class: "text-faint text-[12px]", "Its chats stay in the list, marked worktree removed." } }
                            },
                            _ if refused => rsx! {
                                if i.uncommitted > 0 {
                                    div { class: "remove-uncommitted {BAD}",
                                        if i.uncommitted == 1 { "1 file has uncommitted changes." } else { "{i.uncommitted} files have uncommitted changes." }
                                    }
                                }
                                if let Some(w) = &i.working {
                                    div { class: "remove-working {BAD}", "{working_words(w, \"in it\")}. Removing it would take the files from under it." }
                                }
                                if unmerged {
                                    div { class: "remove-unmerged {WARN}", "{count_words(i.commits, \"commit\")} on {branch.clone().unwrap_or_default()} not in {into}; the branch is kept." }
                                }
                                div { class: "text-faint text-[12px]", "Commit them, or open its Git view; the branch is kept either way." }
                            },
                            _ => rsx! {
                                if unmerged {
                                    div { class: "remove-unmerged {WARN}",
                                        {format!("{} on {} {} not in {into}: the branch is kept, with them.", count_words(i.commits, "commit"), branch.clone().unwrap_or_default(), if i.commits == 1 { "is" } else { "are" })}
                                    }
                                } else if let Some(b) = &branch {
                                    div { class: "remove-merged text-muted text-[12.5px]", "{b} is merged into {into}. Nothing uncommitted." }
                                } else {
                                    div { class: "text-muted text-[12.5px]", "It is on no branch. Nothing uncommitted." }
                                }
                                div { class: "remove-ignored flex flex-col gap-1 text-[12px]",
                                    match &s {
                                        None => rsx! { span { class: "text-faint", "measuring its folder…" } },
                                        Some(s) if s.ignored.is_empty() => rsx! { span { class: "text-muted", "Its folder goes: {size_words(s.folder_bytes)}. Nothing in it is ignored by git." } },
                                        Some(s) => rsx! {
                                            span { class: "text-muted", "Its folder goes: {size_words(s.folder_bytes)}, of it {size_words(s.ignored_bytes)} ignored and not in git:" }
                                            div { class: "flex flex-col gap-[2px] pl-1",
                                                for x in s.ignored.iter().take(3) {
                                                    div { key: "{x.path}", class: "ignored-row flex gap-3 font-mono text-[11.5px] text-fg-dim", "data-path": "{x.path}",
                                                        span { class: "truncate min-w-0", "{x.path}" }
                                                        span { class: "ml-auto shrink-0 text-muted", "{size_words(x.bytes)}" }
                                                    }
                                                }
                                                if s.ignored.len() > 3 {
                                                    span { class: "text-faint text-[11.5px]", "and {s.ignored.len() - 3} more" }
                                                }
                                            }
                                        },
                                    }
                                }
                                if i.merged {
                                    if let Some(b) = branch.clone() {
                                        label { class: "flex gap-2.5 items-start px-3 py-[9px] rounded-[8px] border border-line2 cursor-pointer hover:border-blue/60",
                                            input { r#type: "checkbox", class: "remove-branch-tick mt-[3px] accent-blue", checked: tick(),
                                                onchange: move |e| tick.set(e.checked()),
                                            }
                                            div { class: "text-fg text-[12.5px]", "Also delete the branch {b}"
                                                span { class: "block text-muted text-[11.5px]", "it is merged into {into}" }
                                            }
                                        }
                                    }
                                }
                                if chats > 0 {
                                    div { class: "text-faint text-[12px]", {format!("Its {} in the list, marked worktree removed.", if chats == 1 { "chat stays" } else { "chats stay" })} }
                                }
                                if let RemovePhase::Failed(w) = ph.clone() { div { class: "remove-failed {BAD}", "{w}" } }
                            },
                        }
                    }
                } else if err().is_none() {
                    div { class: "text-faint text-[12px]", "reading the worktree…" }
                }
                div { class: "flex gap-2 justify-end",
                    if matches!(ph, RemovePhase::Done(_)) {
                        button { class: "remove-close {GO}", onclick: move |_| on_close.call(()), "Close" }
                    } else if refused {
                        button { class: "remove-close {BTN}", onclick: move |_| on_close.call(()), "Close" }
                        button { class: "remove-open-git {GO}", onclick: open_git, "Open Git" }
                    } else if i.is_some() {
                        button { class: "remove-cancel {BTN}", onclick: move |_| on_close.call(()), "Cancel" }
                        button { class: "remove-go h-7 px-3 rounded-[7px] bg-red text-bg font-semibold text-[12.5px] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed",
                            disabled: !matches!(ph, RemovePhase::Ready | RemovePhase::Failed(_)),
                            onclick: go,
                            if matches!(ph, RemovePhase::Removing) { "Removing…" } else { "Remove" }
                        }
                    }
                }
            }
        }
    }
}
