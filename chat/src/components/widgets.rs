//! Widgets in panes: the Git widget (history graph, status, diffs; read-only) and the
//! Code widget (file tree, tabs, the Dioxus team's code editor, find, go to line, save, and the
//! on-disk prompt; Markdown formatted and pictures fitted). Both are bound to one folder and ask the host through `host/git`.

use std::{collections::{BTreeSet, HashMap, HashSet}, rc::Rc};

use dioxus::prelude::*;
use dioxus_code::Theme;
use dioxus_code_editor::{CodeEditor, Language};
use serde::de::DeserializeOwned;
use wire::{FileText, GitFile, GitLog, GitRequest, GitShow, GitStatus, PaneWidget, WidgetKind};

use super::{
    BranchIcon,
    lane_gutter::LaneGutter,
};
use crate::{lanegraph::Dot, model::ChatIntent};

/// The page's way to ask the host a `host/git` question; the answer comes back on the receiver.
#[derive(Clone)]
pub struct GitCall(pub Rc<dyn Fn(GitRequest) -> futures::channel::oneshot::Receiver<Result<serde_json::Value, String>>>);

/// Ask, and read the answer as `T`.
pub async fn ask<T: DeserializeOwned>(call: &GitCall, r: GitRequest) -> Result<T, String> {
    let rx = (call.0)(r);
    let v = rx.await.map_err(|_| "no answer from the host".to_string())??;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Ask, giving up after `ms`: a lost answer ends in a plain error, never a view stuck on
/// "reading…".
pub async fn ask_within<T: DeserializeOwned>(call: &GitCall, r: GitRequest, ms: i32) -> Result<T, String> {
    use futures::future::{Either, select};
    let a = Box::pin(ask::<T>(call, r));
    let t = Box::pin(crate::clock::sleep_ms(ms));
    match select(a, t).await {
        Either::Left((r, _)) => r,
        Either::Right(_) => Err(format!("git gave no answer within {} s; trying again", ms / 1000)),
    }
}

thread_local! {
    /// Each folder's last Git status and history: a view that is drawn again (a split, a
    /// move) shows them at once while it asks again.
    static GIT_LAST: std::cell::RefCell<std::collections::HashMap<String, (Option<GitStatus>, Option<GitLog>)>> = Default::default();
}

/// A request to show a file in a Code widget: (pane, path, line, a counter so the same file can be
/// asked for again).
pub type CodeJump = Signal<Option<(String, String, Option<u32>, u64)>>;

fn ago(secs: i64) -> String {
    let now = crate::clock::now_secs();
    crate::clock::ago(secs, now)
}

fn short_sha(s: &str) -> &str {
    &s[..s.len().min(7)]
}

pub(crate) fn folder_name(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_owned()
}

/// A Code tab's name: the file's, or "picture 3f9a12c0" for a chat's picture.
fn tab_name(path: &str) -> String {
    match path.strip_prefix(wire::shows::CHAT_PICTURE) {
        Some(f) => format!("picture {}", folder_name(f).chars().take(8).collect::<String>()),
        None => folder_name(path),
    }
}

/// A unified diff, coloured by line.
#[component]
pub fn DiffText(text: String) -> Element {
    rsx! {
        div { class: "diff-text font-mono text-[11.5px] leading-[18px] whitespace-pre overflow-auto min-h-0",
            for (i, l) in text.lines().enumerate() {
                {
                    let cls = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
                        "text-faint px-2"
                    } else if l.starts_with('+') {
                        "bg-diff-add text-diff-add-ink px-2"
                    } else if l.starts_with('-') {
                        "bg-diff-del text-diff-del-ink px-2"
                    } else if l.starts_with("@@") {
                        "bg-diff-hunk text-blue px-2"
                    } else {
                        "text-fg-dim px-2"
                    };
                    rsx! { div { key: "{i}", class: "{cls}", if l.is_empty() { " " } else { "{l}" } } }
                }
            }
        }
    }
}

fn code_cls(code: &str) -> &'static str {
    match code {
        "M" => "text-yellow",
        "A" | "??" => "text-green",
        "D" => "text-red",
        "R" => "text-blue",
        _ => "text-fg-dim",
    }
}

/// What the Git widget's right side shows.
#[derive(Clone, PartialEq)]
enum Detail {
    None,
    Commit(String),
    File(String, bool),
}

#[component]
pub(crate) fn GitWidget(pane: String, folder: String, #[props(default)] mode: Option<String>, on_intent: EventHandler<ChatIntent>) -> Element {
    let call = use_context::<GitCall>();
    // One branch's history or a comparison of two; none: every branch.
    let shown_mode = mode.as_ref().and_then(|m| crate::copies::git_mode(std::slice::from_ref(m)));
    let range = shown_mode.as_ref().map(|m| m.1.clone());
    let shown_review = shown_mode.as_ref().is_some_and(|m| m.0 == "review");
    let last = if range.is_some() { Default::default() } else { GIT_LAST.with(|m| m.borrow().get(&folder).cloned()).unwrap_or_default() };
    let (last_s, last_l) = (last.0.clone(), last.1.clone());
    let mut status = use_signal(move || last_s);
    let mut log = use_signal(move || last_l);
    let mut err = use_signal(|| None::<String>);
    let mut log_err = use_signal(|| None::<String>);
    let mut detail = use_signal(|| Detail::None);
    let mut show = use_signal(|| None::<GitShow>);
    let mut file_diff = use_signal(|| None::<String>);
    let mut untracked_open = use_signal(|| false);
    // File heat on the changed files, asked with the status.
    let mut heat = use_signal(|| None::<wire::FolderHeat>);
    let heat_mode = crate::heat::use_heat_mode();
    // Folded runs the person opened, by their first commit.
    let mut opened = use_signal(BTreeSet::<String>::new);
    // Finishing a copy: the dialog open, and in review mode the whole change and the
    // branches it could be reviewed against.
    let mut finishing = use_signal(|| None::<super::finish::Finishing>);
    let mut review = use_signal(|| None::<Result<GitShow, String>>);
    let mut review_branches = use_signal(Vec::<String>::new);
    let copies_ctx = try_use_context::<super::branch_menu::CopiesCtx>();
    // Live: asked again every 3 s while shown (a file an agent writes appears without a refresh).
    {
        let call = call.clone();
        let folder = folder.clone();
        let range = range.clone();
        use_future(move || {
            let call = call.clone();
            let folder = folder.clone();
            let range = range.clone();
            async move {
                loop {
                    match ask_within::<GitStatus>(&call, GitRequest::Status { folder: folder.clone() }, 6000).await {
                        Ok(s) => {
                            if status.peek().as_ref() != Some(&s) {
                                status.set(Some(s));
                            }
                            if err.peek().is_some() {
                                err.set(None);
                            }
                        }
                        Err(e) => err.set(Some(e)),
                    }
                    // A repository may have no history yet, or git may refuse it: say so, never a blank.
                    let is_repo = status.peek().as_ref().is_none_or(|s| s.repo);
                    if is_repo {
                        match ask_within::<GitLog>(&call, GitRequest::Log { folder: folder.clone(), limit: 300, range: range.clone() }, 6000).await {
                            Ok(l) => {
                                if log.peek().as_ref() != Some(&l) {
                                    log.set(Some(l));
                                }
                                if log_err.peek().is_some() {
                                    log_err.set(None);
                                }
                            }
                            Err(e) => log_err.set(Some(if e.contains("does not have any commits") { "No commits yet.".to_owned() } else { e })),
                        }
                    }
                    // Review changes: the whole change against the branch named, asked again each time.
                    if let Some(into) = range.as_deref().filter(|_| is_repo && shown_review).map(crate::copies::review_into) {
                        let got = ask_within::<GitShow>(&call, GitRequest::Review { folder: folder.clone(), into: into.to_owned() }, 8000).await;
                        if review.peek().as_ref() != Some(&got) {
                            review.set(Some(got));
                        }
                        if review_branches.peek().is_empty() {
                            if let Ok(i) = ask::<wire::FinishInfo>(&call, GitRequest::Finish { folder: folder.clone(), into: None, sizes: false }).await {
                                review_branches.set(i.branches);
                            }
                        }
                    }
                    // File heat after the history, so heat never holds the history up.
                    if is_repo {
                        if let Ok(h) = ask_within::<wire::FolderHeat>(&call, GitRequest::Heat { folder: folder.clone() }, 6000).await {
                            if heat.peek().as_ref() != Some(&h) {
                                heat.set(Some(h));
                            }
                        }
                    }
                    if range.is_none() {
                        let f = folder.clone();
                        let kept = (status.peek().clone(), log.peek().clone());
                        GIT_LAST.with(|m| m.borrow_mut().insert(f, kept));
                    }
                    crate::clock::sleep_ms(3000).await;
                }
            }
        });
    }
    // The selected commit's files and diff, or the selected file's diff.
    {
        let call = call.clone();
        let folder = folder.clone();
        use_effect(move || {
            let d = detail();
            let call = call.clone();
            let folder = folder.clone();
            spawn(async move {
                match d {
                    Detail::Commit(sha) => {
                        show.set(ask::<GitShow>(&call, GitRequest::Show { folder, sha }).await.ok());
                    }
                    Detail::File(path, staged) => {
                        file_diff.set(ask::<String>(&call, GitRequest::Diff { folder, path, staged }).await.ok());
                    }
                    Detail::None => {}
                }
            });
        });
    }
    let st = status();
    let lg = log();
    if let Some(e) = err() {
        if st.is_none() {
            return rsx! { div { class: "widget-error p-4 text-red text-[12.5px]", "{e}" } };
        }
    }
    if st.as_ref().is_some_and(|s| !s.repo) {
        return rsx! { div { class: "p-4 text-faint text-[12.5px]", "{folder} is not a git repository." } };
    }
    let commits = lg.as_ref().map(|l| l.commits.clone()).unwrap_or_default();
    let head = lg.as_ref().and_then(|l| l.head.clone());
    let (graph, lanes_n) = git_graph(&commits, head.as_deref());
    // Folds (the lane graph's rule): a run of more than 8 commits alone on one lane, with
    // no ref and no merge, keeps its first 3 and folds the rest to one line until opened.
    let folds = git_folds(&commits, &graph, head.as_deref());
    let mode = heat_mode();
    let heat_of: HashMap<String, f64> = heat().map(|h| crate::heat::by_path(&h, mode, "")).unwrap_or_default();
    let git_folder = folder.clone();
    let file_row = |f: &GitFile, staged: bool, sel: bool| {
        let hot = heat_of.get(&f.path).copied().unwrap_or(0.0);
        let (h_lines, h_level) = crate::heat::attrs(hot);
        let path = f.path.clone();
        let (a, r) = (f.added, f.removed);
        let code = f.code.clone();
        rsx! {
            div { key: "{staged}{f.path}", class: if sel { "git-file relative flex items-center gap-2 px-2 py-[3px] rounded-[6px] bg-raised cursor-pointer" } else { "git-file relative flex items-center gap-2 px-2 py-[3px] rounded-[6px] hover:bg-raised cursor-pointer" },
                "data-path": "{f.path}", "data-heat": "{h_lines}", "data-heat-level": "{h_level}",
                onclick: move |_| detail.set(Detail::File(path.clone(), staged)),
                crate::heat::HeatBack { lines: hot }
                span { class: "relative z-[1] w-4 shrink-0 font-mono text-[11px] font-bold {code_cls(&code)}", if code == "??" { "U" } else { "{code}" } }
                span { class: "git-file-name relative z-[1] font-mono text-[12px] text-fg truncate min-w-0", "{crate::safeshare::rel(&git_folder, &f.path, true)}" }
                span { class: "relative z-[1] ml-auto shrink-0 text-[11px]", span { class: "text-green", "+{a} " } if r > 0 { span { class: "text-red", "−{r}" } } }
            }
        }
    };
    let det = detail();
    rsx! {
        div { class: "git-widget flex-1 min-h-0 flex flex-col overflow-y-auto @[900px]:grid @[900px]:grid-cols-[minmax(220px,26%)_minmax(0,1fr)_minmax(0,1fr)] @[900px]:overflow-hidden text-[12.5px]",
            // Status.
            div { class: "git-status shrink-0 @[900px]:min-h-0 @[900px]:overflow-y-auto border-b @[900px]:border-b-0 @[900px]:border-r border-raised p-3 flex flex-col gap-1",
                if let Some(s) = &st {
                    div { class: "git-heat-bar flex items-center gap-2 pb-2", crate::heat::HeatSwitch { mode: heat_mode } }
                    div { class: "flex items-center gap-1.5 text-fg-strong font-semibold", BranchIcon { size: 13 } "{s.branch.clone().unwrap_or_else(|| \"(detached)\".into())}" }
                    if let Some(root) = &s.copy_of {
                        div { class: "git-copy-of flex items-center gap-1.5 text-faint text-[11.5px]", title: "{root}",
                            span { class: "text-purple", super::CopyIcon { size: 12 } }
                            "worktree of {folder_name(root)}"
                        }
                        {
                            let (call, folder, pane) = (call.clone(), folder.clone(), pane.clone());
                            rsx! {
                                super::finish::FinishButtons {
                                    on_review: move |_| super::finish::start_review(call.clone(), folder.clone(), pane.clone(), false, on_intent, EventHandler::new(|_| {})),
                                    on_merge: move |_| finishing.set(Some(super::finish::Finishing::Merge)),
                                    on_remove: move |_| finishing.set(Some(super::finish::Finishing::Remove)),
                                }
                            }
                        }
                    }
                    div { class: "git-sync text-faint text-[11.5px] pb-2",
                        match &s.upstream {
                            Some(u) if s.ahead == 0 && s.behind == 0 => rsx! { "up to date with {u}" },
                            Some(u) => rsx! { "{s.ahead} ahead, {s.behind} behind {u}" },
                            None => rsx! { "no upstream" },
                        }
                    }
                    div { class: "git-count text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pt-1", "data-kind": "staged", "Staged " span { class: "text-fg-dim", "{s.n_staged}" } }
                    for f in s.staged.iter() { {file_row(f, true, det == Detail::File(f.path.clone(), true))} }
                    div { class: "git-count text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pt-2", "data-kind": "changed", "Changes " span { class: "text-fg-dim", "{s.n_changed}" } }
                    for f in s.changed.iter() { {file_row(f, false, det == Detail::File(f.path.clone(), false))} }
                    div { class: "git-count text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pt-2 cursor-pointer", "data-kind": "untracked",
                        onclick: move |_| untracked_open.toggle(),
                        "Untracked " span { class: "text-fg-dim", "{s.n_untracked}" } if untracked_open() { " ▾" } else { " ▸" }
                    }
                    if untracked_open() {
                        for f in s.untracked.iter() { {file_row(f, false, det == Detail::File(f.path.clone(), false))} }
                    }
                } else {
                    div { class: "git-reading text-faint", "reading…" }
                }
            }
            // History.
            div { class: "git-history shrink-0 max-h-[60vh] overflow-y-auto @[900px]:max-h-none @[900px]:min-h-0 border-b @[900px]:border-b-0 @[900px]:border-r border-raised py-2",
                if let Some((kind, r)) = shown_mode.clone() {
                    {
                        let into = crate::copies::review_into(&r).to_owned();
                        let this = st.as_ref().and_then(|s| s.branch.clone()).unwrap_or_else(|| "this branch".into());
                        let words = match kind {
                            "history" => format!("History of {r}"),
                            "review" => format!("Review {this} against {into} · {} on it", crate::copies::count_words(commits.len() as u32, "commit")),
                            _ => {
                                let (a, b) = r.split_once("...").unwrap_or((r.as_str(), ""));
                                format!("{a} compared with {b} · the commits on either side")
                            }
                        };
                        let (pane, folder) = (pane.clone(), folder.clone());
                        rsx! {
                            div { class: "git-mode mx-2 mb-2 flex items-center gap-2 px-2.5 py-1.5 rounded-[8px] border border-tree-line bg-raised text-fg text-[12px]", "data-mode": "{kind}",
                                span { class: "text-blue", BranchIcon { size: 13 } }
                                span { class: "truncate min-w-0", "{words}" }
                                if kind == "review" && !review_branches().is_empty() {
                                    {
                                        let (pane, folder) = (pane.clone(), folder.clone());
                                        rsx! {
                                            select { class: "review-against ml-1 h-6 max-w-[160px] px-1.5 rounded-md border border-line2 bg-bg text-fg-dim text-[11.5px] outline-none focus:border-blue",
                                                title: "Review against another branch",
                                                value: "{into}",
                                                onchange: move |e| on_intent.call(ChatIntent::PaneWidget { pane: pane.clone(), kind: Some(WidgetKind::new("git")), folder: Some(folder.clone()), open: Some(vec![format!("review:{}", e.value())]) }),
                                                for b in review_branches().iter() {
                                                    option { key: "{b}", value: "{b}", selected: *b == into, "{b}" }
                                                }
                                            }
                                        }
                                    }
                                }
                                if kind == "review" && det != Detail::None {
                                    button { class: "git-review-whole shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg",
                                        title: "The whole change again",
                                        onclick: move |_| detail.set(Detail::None),
                                        "Whole change"
                                    }
                                }
                                button { class: "git-mode-clear ml-auto shrink-0 h-6 px-2 rounded-md border border-line2 bg-card text-fg-dim text-[11.5px] cursor-pointer hover:text-fg",
                                    title: "Every branch's history",
                                    onclick: move |_| on_intent.call(ChatIntent::PaneWidget { pane: pane.clone(), kind: Some(WidgetKind::new("git")), folder: Some(folder.clone()), open: Some(vec![]) }),
                                    "All branches"
                                }
                            }
                        }
                    }
                }
                div { class: "px-3 pb-1 text-faint text-[10.5px] font-bold tracking-[.12em] uppercase", "History" }
                if commits.is_empty() {
                    div { class: "git-history-note px-3 py-1 text-faint text-[12px]", "data-state": if log_err().is_some() { "error" } else if lg.is_some() { "empty" } else { "reading" },
                        match (log_err(), &lg) {
                            (Some(e), _) => rsx! { "{e}" },
                            (None, Some(_)) => rsx! { "No commits yet." },
                            (None, None) => rsx! { "reading…" },
                        }
                    }
                }
                for (n, (c, g)) in commits.iter().zip(graph.iter()).enumerate() {
                    {
                        let fold = folds.iter().find(|f| f.0 <= n && n < f.0 + f.1).copied();
                        let open = fold.is_some_and(|f| opened.read().contains(&commits[f.0].sha));
                        let sha = c.sha.clone();
                        let sel = det == Detail::Commit(c.sha.clone());
                        let refs = c.refs.clone();
                        let dot = if c.parents.len() > 1 { Dot::Hollow } else { Dot::Filled };
                        match fold {
                            // The folded run: its first commit's row draws it, as one hollow node.
                            Some((start, len)) if !open && n == start => {
                                let key = commits[start].sha.clone();
                                rsx! {
                                    div { key: "fold{c.sha}", class: "git-fold flex items-center gap-2 h-[26px] pr-3 hover:bg-raised cursor-pointer text-faint",
                                        "data-commits": "{len}",
                                        onclick: move |_| { opened.write().insert(key.clone()); },
                                        LaneGutter { row: g.clone(), lanes: lanes_n, node_y: 13.0, dot: Dot::Hollow }
                                        span { class: "text-[11.5px]", "… {len} commits · click to show" }
                                    }
                                }
                            }
                            Some(_) if !open => rsx! {},
                            _ => rsx! {
                                div { key: "{c.sha}", class: if sel { "git-commit flex items-center gap-2 h-[26px] pr-3 bg-raised cursor-pointer" } else { "git-commit flex items-center gap-2 h-[26px] pr-3 hover:bg-raised cursor-pointer" },
                                    "data-sha": "{c.sha}", "data-parents": "{c.parents.len()}", "data-lane": "{g.lane}", "data-colour": "{g.colour}",
                                    onclick: move |_| detail.set(Detail::Commit(sha.clone())),
                                    LaneGutter { row: g.clone(), lanes: lanes_n, node_y: 13.0, dot }
                                    span { class: "font-mono text-[11.5px] text-blue shrink-0", "{short_sha(&c.sha)}" }
                                    span { class: "text-fg truncate min-w-0", "{c.subject}" }
                                    for r in refs.iter().take(3) {
                                        span { class: if r.starts_with("HEAD") { "git-ref shrink-0 px-1.5 h-[18px] rounded-full bg-blue text-bg text-[10.5px] font-semibold grid place-items-center" } else { "git-ref shrink-0 px-1.5 h-[18px] rounded-full border border-green/50 text-green text-[10.5px] grid place-items-center" },
                                            {r.trim_start_matches("HEAD -> ").to_owned()}
                                        }
                                    }
                                    span { class: "ml-auto shrink-0 text-faint text-[11px]", "{c.author} · {ago(c.at)}" }
                                }
                            },
                        }
                    }
                }
            }
            // The selected commit or file.
            div { class: "git-detail shrink-0 @[900px]:min-h-0 flex flex-col",
                match det {
                    Detail::Commit(sha) => {
                        let c = commits.iter().find(|c| c.sha == sha).cloned().unwrap_or_default();
                        let s = show();
                        rsx! {
                            div { class: "px-3 py-2 border-b border-raised",
                                div { class: "text-fg-strong font-semibold", span { class: "font-mono text-blue mr-2", "{short_sha(&c.sha)}" } "{c.subject}" }
                                div { class: "text-faint text-[11.5px]", "{c.author} · {ago(c.at)}" if let Some(s) = &s { " · {s.files.len()} files" } }
                            }
                            if let Some(s) = s {
                                div { class: "commit-files px-2 py-1 border-b border-raised max-h-[40%] overflow-y-auto",
                                    for f in s.files.iter() {
                                        div { key: "{f.path}", class: "flex gap-2 px-1 py-[2px] font-mono text-[12px]",
                                            span { class: "w-3 {code_cls(&f.code)}", "{f.code}" }
                                            span { class: "truncate min-w-0 text-fg", "{crate::safeshare::rel(&folder, &f.path, true)}" }
                                            span { class: "ml-auto text-[11px]", span { class: "text-green", "+{f.added} " } span { class: "text-red", "−{f.removed}" } }
                                        }
                                    }
                                }
                                DiffText { text: s.diff.clone() }
                            }
                        }
                    }
                    Detail::File(path, staged) => {
                        let p2 = path.clone();
                        let pane = pane.clone();
                        rsx! {
                            div { class: "flex items-center gap-2 px-3 py-2 border-b border-raised",
                                span { class: "font-mono text-fg-strong truncate", "{crate::safeshare::rel(&folder, &path, true)}" }
                                if staged { span { class: "text-faint text-[11px]", "staged" } }
                                button { class: "open-in-code ml-auto h-6 px-2 rounded-md border border-line2 bg-card text-fg text-[11.5px] cursor-pointer",
                                    onclick: move |_| on_intent.call(ChatIntent::OpenInCode { folder: String::new(), path: p2.clone(), line: None, from_pane: Some(pane.clone()) }),
                                    "Open in Code"
                                }
                            }
                            if let Some(d) = file_diff() { DiffText { text: d } }
                        }
                    }
                    Detail::None if shown_review => {
                        let into = range.as_deref().map(crate::copies::review_into).unwrap_or_default().to_owned();
                        let this = st.as_ref().and_then(|s| s.branch.clone()).unwrap_or_else(|| "this branch".into());
                        match review() {
                            None => rsx! { div { class: "p-4 text-faint", "reading the change…" } },
                            Some(Err(e)) => rsx! { div { class: "git-review-error p-4 text-red text-[12.5px]", "{e}" } },
                            Some(Ok(r)) => rsx! {
                                div { class: "git-review flex flex-col min-h-0",
                                    div { class: "px-3 py-2 border-b border-raised",
                                        div { class: "text-fg-strong font-semibold", "The whole change on {this}" }
                                        div { class: "text-faint text-[11.5px]", "since it left {into} · {crate::copies::count_words(r.files.len() as u32, \"file\")}" }
                                    }
                                    if r.files.is_empty() {
                                        div { class: "p-4 text-faint", "Nothing on {this} that {into} doesn't have." }
                                    }
                                    div { class: "commit-files px-2 py-1 border-b border-raised max-h-[40%] overflow-y-auto",
                                        for f in r.files.iter() {
                                            div { key: "{f.path}", class: "review-file flex gap-2 px-1 py-[2px] font-mono text-[12px]", "data-path": "{f.path}",
                                                span { class: "w-3 {code_cls(&f.code)}", "{f.code}" }
                                                span { class: "truncate min-w-0 text-fg", "{crate::safeshare::rel(&folder, &f.path, true)}" }
                                                span { class: "ml-auto text-[11px]", span { class: "text-green", "+{f.added} " } span { class: "text-red", "−{f.removed}" } }
                                            }
                                        }
                                    }
                                    DiffText { text: r.diff.clone() }
                                }
                            },
                        }
                    }
                    Detail::None => rsx! { div { class: "p-4 text-faint", "Select a commit or a file." } },
                }
            }
        }
        match finishing() {
            Some(super::finish::Finishing::Merge) => {
                let (pane, folder) = (pane.clone(), folder.clone());
                rsx! {
                    super::finish::MergeAsk { copy: folder.clone(), pane: pane.clone(),
                        on_close: move |_| finishing.set(None),
                        on_changed: move |_| if let Some(c) = copies_ctx { c.again() },
                        on_remove: move |_| finishing.set(Some(super::finish::Finishing::Remove)),
                        on_intent,
                    }
                }
            }
            Some(super::finish::Finishing::Remove) => {
                let (pane, folder) = (pane.clone(), folder.clone());
                let pane2 = pane.clone();
                let root = st.as_ref().and_then(|s| s.copy_of.clone());
                rsx! {
                    super::finish::RemoveAsk { copy: folder.clone(), pane: pane.clone(),
                        on_close: move |_| finishing.set(None),
                        on_changed: move |_| if let Some(c) = copies_ctx { c.again() },
                        // Its folder is gone: this view shows its repository's instead.
                        on_removed: move |_| {
                            finishing.set(None);
                            if let Some(r) = root.clone() {
                                on_intent.call(ChatIntent::PaneWidget { pane: pane2.clone(), kind: Some(WidgetKind::new("git")), folder: Some(r), open: Some(vec![]) });
                            }
                        },
                        on_intent,
                    }
                }
            }
            None => rsx! {},
        }
    }
}

/// One open file in the Code widget.
#[derive(Clone, PartialEq, Default)]
struct Buf {
    text: String,
    saved: String,
    mtime: u64,
    /// Changed on disk since it was read or saved.
    disk: bool,
    error: Option<String>,
    /// Bumped when the text is replaced from outside (a reload): the editor is drawn afresh, since
    /// its text box keeps what was typed over a changed value.
    generation: u32,
    /// A picture: not read as text; shown from the host's folder route.
    image: bool,
}

/// How Code shows a file: each kind its own view, chosen here only.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum View {
    Text,
    /// Formatted, with a switch to its text.
    Markdown,
    /// A picture: PNG, JPEG, GIF, WebP.
    Image,
    /// A picture that is also text: shown as the picture, with a switch to its text.
    Svg,
    /// A video, or a sound: played, never read as text.
    Video,
}

pub(crate) fn view_of(path: &str) -> View {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "md" | "markdown" => View::Markdown,
        "png" | "jpg" | "jpeg" | "gif" | "webp" => View::Image,
        "svg" => View::Svg,
        e if super::video::VIDEO_EXTS.contains(&e) || super::video::SOUND_EXTS.contains(&e) => View::Video,
        _ => View::Text,
    }
}

/// Markdown opens formatted or as text, as it was last chosen (kept in this browser).
const MD_VIEW_KEY: &str = "agent-chat.code-md-view";

fn md_text_chosen() -> bool {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten()).and_then(|s| s.get_item(MD_VIEW_KEY).ok().flatten()).as_deref() == Some("text")
}

fn keep_md_choice(text: bool) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(MD_VIEW_KEY, if text { "text" } else { "formatted" });
    }
}

/// A file's size on disk, from the host's answer to a HEAD request for it.
pub(crate) async fn bytes_at(url: &str) -> Option<u64> {
    use wasm_bindgen::JsCast;
    let auth_url = crate::link::auth_asset_url_now(url);
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    let w = web_sys::window()?;
    let r = wasm_bindgen_futures::JsFuture::from(w.fetch_with_str_and_init(&auth_url, &init)).await.ok()?;
    let r: web_sys::Response = r.dyn_into().ok()?;
    r.headers().get("content-length").ok()??.parse().ok()
}

/// Bytes in words: 188 KB, 1.4 MB.
pub(crate) fn size_words(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{} KB", (n as f64 / 1024.0).round() as u64),
        1_048_576..1_073_741_824 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", n as f64 / 1_073_741_824.0),
    }
}

/// The tree path's root key ("" for a single folder).
fn tree_key(roots: &[(String, String)], p: &str) -> String {
    match roots {
        [(k, _)] if k.is_empty() => String::new(),
        _ => p.split_once('/').map(|(k, _)| k).unwrap_or(p).to_owned(),
    }
}

fn language_of(path: &str) -> Language {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let slug = match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "toml" => "toml",
        "md" => "markdown",
        "json" => "json",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "css" => "css",
        "html" | "htm" => "html",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" => "bash",
        _ => "",
    };
    Language::from_slug(slug).or_else(|| Language::detect(path)).unwrap_or(Language::Markdown)
}

fn language_name(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "rs" => "Rust",
        "py" => "Python",
        "toml" => "TOML",
        "md" => "Markdown",
        "json" => "JSON",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" => "TypeScript",
        "css" => "CSS",
        "html" | "htm" => "HTML",
        "yaml" | "yml" => "YAML",
        "sh" | "bash" => "Bash",
        _ => "Text",
    }
}

/// The editor's text box inside this pane.
fn textarea_in(pane: &str) -> Option<web_sys::HtmlTextAreaElement> {
    use wasm_bindgen::JsCast;
    web_sys::window()?
        .document()?
        .query_selector(&format!("[data-pane='{pane}'] .dxc-editor-input"))
        .ok()??
        .dyn_into()
        .ok()
}

/// Put the caret at a byte offset in the editor and scroll its line into view.
fn select_at(pane: &str, text: &str, start: usize, end: usize) {
    let Some(t) = textarea_in(pane) else { return };
    let units = |b: usize| text[..b.min(text.len())].encode_utf16().count() as u32;
    let _ = t.focus();
    let _ = t.set_selection_range(units(start), units(end));
    let line = text[..start.min(text.len())].matches('\n').count() as f64;
    if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(&format!("[data-pane='{pane}'] .dxc-editor")).ok().flatten()) {
        let h = root.client_height() as f64;
        root.set_scroll_top((line * 20.0 - h / 3.0).max(0.0) as i32);
    }
}

const CODE_HIDDEN_KEY: &str = "pioneer.codeTree.showHidden";

fn read_code_hidden() -> bool {
    match web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(CODE_HIDDEN_KEY).ok().flatten())
        .as_deref()
    {
        Some("0") => false,
        _ => true,
    }
}

fn save_code_hidden(on: bool) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(CODE_HIDDEN_KEY, if on { "1" } else { "0" });
    }
}

#[component]
pub(crate) fn CodeWidget(pane: String, widget: PaneWidget, on_intent: EventHandler<ChatIntent>) -> Element {
    let improved = true;
    let call = use_context::<GitCall>();
    let jump = try_use_context::<CodeJump>();
    let folder = widget.folder.clone();
    let open = widget.open.clone();
    // The folders it shows: its one folder, or every folder of the tab's project, each a
    // root of the tree named by its folder's name. Paths in a project view start with that name.
    let multi = folder == wire::PROJECT_FOLDERS;
    let roots_now: Vec<(String, String)> = if multi {
        let pctx = try_use_context::<super::PaneCtx>();
        let folders = pctx.map(|c| {
            let w = c.ws.read();
            super::workspace_view::pane_tab(&w, &pane).and_then(|t| super::workspace_view::project_of(&w, t)).map(|p| p.folders.clone()).unwrap_or_default()
        }).unwrap_or_default();
        root_keys(&folders)
    } else {
        vec![(String::new(), folder.clone())]
    };
    let mut roots = use_signal(|| roots_now.clone());
    if *roots.peek() != roots_now {
        roots.set(roots_now.clone());
    }
    // The tree, one folder level at a time: each loaded folder's entries, by its path in the
    // tree ("" for a single folder's top; a root's name in a project view). Nothing lists it whole.
    let mut levels = use_signal(HashMap::<String, Vec<wire::PathEntry>>::new);
    // Names matching the filter, found across the whole tree by the host, as they come; and how many
    // folders it has looked through, and whether it is done.
    let mut found = use_signal(Vec::<String>::new);
    // Of those, the ones git ignores (dimmed, as in the tree).
    let mut found_dim = use_signal(HashSet::<String>::new);
    let mut finding = use_signal(|| (0u64, false));
    let mut statuses = use_signal(HashMap::<String, GitStatus>::new);
    // File heat, each root's from its own repository, asked with the git colours.
    let mut heats = use_signal(HashMap::<String, wire::FolderHeat>::new);
    let heat_mode = crate::heat::use_heat_mode();
    let mut filter = use_signal(String::new);
    let mut show_hidden = use_signal(move || if improved { read_code_hidden() } else { false });
    let mut refresh_tick = use_signal(|| 0u64);
    let mut selected_dir = use_signal(String::new);
    let mut creating_dir = use_signal(|| None::<String>);
    let mut new_dir_name = use_signal(String::new);
    let mut create_dir_err = use_signal(|| None::<String>);
    let mut create_dir_busy = use_signal(|| false);
    let mut dock_right = use_signal(|| false);
    let mut collapsed = use_signal(|| false);
    let mut tree_w = use_signal(|| 240.0f64);
    let mut dragging = use_signal(|| None::<(f64, f64)>);
    let mut expanded = use_signal(BTreeSet::<String>::new);
    let mut opened_roots = use_signal(BTreeSet::<String>::new);
    let mut active = use_signal(|| open.last().cloned());
    let mut bufs = use_signal(HashMap::<String, Buf>::new);
    let mut find = use_signal(|| None::<String>);
    let mut goto = use_signal(|| None::<String>);
    let mut caret = use_signal(|| (1usize, 1usize));
    // Formatted or Text for Markdown, as last chosen; an SVG's Image or Text, here only.
    let mut md_text = use_signal(md_text_chosen);
    let mut svg_text = use_signal(|| false);
    let mut last_open = use_signal(|| open.clone());
    // A file added to the open list (from a chat link, the Git widget, the tree) becomes active.
    if *last_open.peek() != open {
        if let Some(new) = open.iter().find(|p| !last_open.peek().contains(p)) {
            active.set(Some(new.clone()));
        }
        last_open.set(open.clone());
    }
    // The tree and the git colours, again every few seconds (each root its own); a root
    // added to the project or taken off it shows at the next look.
    {
        let call = call.clone();
        use_future(move || {
            let call = call.clone();
            async move {
                let mut n = 0u32;
                let mut seen: Vec<(String, String)> = Vec::new();
                loop {
                    let rs = roots.peek().clone();
                    if n % 4 == 0 || rs != seen {
                        // The levels shown, again: each root's top, and every folder that is open.
                        let mut want: Vec<String> = if rs.len() == 1 && rs[0].0.is_empty() { vec![String::new()] } else { rs.iter().map(|(k, _)| k.clone()).collect() };
                        want.extend(expanded.peek().iter().cloned());
                        for d in want {
                            let sh = *show_hidden.peek();
                            if let Ok(l) = load_level(&call, &rs, &d, sh).await {
                                // Drop stale response if `show_hidden` changed while this request was in flight.
                                if *show_hidden.peek() == sh && levels.peek().get(&d) != Some(&l) {
                                    levels.write().insert(d, l);
                                }
                            }
                        }
                        seen = rs.clone();
                    }
                    let mut st = HashMap::new();
                    for (key, abs) in &rs {
                        if let Ok(s) = ask::<GitStatus>(&call, GitRequest::Status { folder: abs.clone() }).await {
                            st.insert(key.clone(), s);
                        }
                    }
                    if *statuses.peek() != st {
                        statuses.set(st);
                    }
                    let mut hs = HashMap::new();
                    for (key, abs) in &rs {
                        if let Ok(h) = ask::<wire::FolderHeat>(&call, GitRequest::Heat { folder: abs.clone() }).await {
                            hs.insert(key.clone(), h);
                        }
                    }
                    if *heats.peek() != hs {
                        heats.set(hs);
                    }
                    // The open files: a write from outside marks them.
                    let open_now: Vec<(String, u64)> = bufs.peek().iter().map(|(p, b)| (p.clone(), b.mtime)).collect();
                    for (p, m) in open_now {
                        let (folder, rel) = split_root(&roots.peek(), &p);
                        if let Ok(t) = ask::<u64>(&call, GitRequest::Stat { folder: folder.clone(), path: rel.clone() }).await {
                            if t > m && m > 0 {
                                // A picture, or a page with no change of yours, shows the new one
                                // anything you are changing asks first, as before.
                                let (image, quiet) = bufs.peek().get(&p).map(|b| (b.image, b.image || (view_of(&p) != View::Text && b.text == b.saved))).unwrap_or((false, false));
                                if image {
                                    if let Some(b) = bufs.write().get_mut(&p) {
                                        b.mtime = t;
                                    }
                                } else if quiet {
                                    if let Ok(f) = ask::<FileText>(&call, GitRequest::Read { folder, path: rel }).await {
                                        if let Some(b) = bufs.write().get_mut(&p) {
                                            if b.text == b.saved {
                                                b.text = f.text.clone();
                                                b.saved = f.text;
                                                b.mtime = f.mtime_ms;
                                                b.generation += 1;
                                            }
                                        }
                                    }
                                } else if let Some(b) = bufs.write().get_mut(&p) {
                                    b.disk = true;
                                }
                            }
                        }
                    }
                    n += 1;
                    crate::clock::sleep_ms(3000).await;
                }
            }
        });
    }
    // Immediate reload when `show_hidden` is toggled or Refresh is clicked (`file-browser-improvements`).
    {
        let call = call.clone();
        use_effect(move || {
            let sh = show_hidden();
            let tick = refresh_tick();
            if !improved {
                return;
            }
            // Skip initial mount unless triggered by a toggle or manual refresh (poller loads initial levels).
            let _ = tick;
            let rs = roots.peek().clone();
            if rs.is_empty() {
                return;
            }
            let mut want: Vec<String> = if rs.len() == 1 && rs[0].0.is_empty() { vec![String::new()] } else { rs.iter().map(|(k, _)| k.clone()).collect() };
            want.extend(expanded.peek().iter().cloned());
            let call = call.clone();
            spawn(async move {
                for d in want {
                    if *show_hidden.peek() != sh {
                        return;
                    }
                    if let Ok(l) = load_level(&call, &rs, &d, sh).await {
                        if *show_hidden.peek() == sh && levels.peek().get(&d) != Some(&l) {
                            levels.write().insert(d, l);
                        }
                    }
                }
            });
        });
    }
    // The filter: the host searches the whole tree, a slice at a time; matches show as they come.
    {
        let call = call.clone();
        use_effect(move || {
            let q = filter().trim().to_lowercase();
            let sh = show_hidden();
            found.set(Vec::new());
            found_dim.set(HashSet::new());
            finding.set((0, false));
            if q.is_empty() {
                return;
            }
            let rs = roots.peek().clone();
            let call = call.clone();
            spawn(async move {
                let current = move || filter.peek().trim().to_lowercase();
                crate::clock::sleep_ms(250).await;
                if current() != q || *show_hidden.peek() != sh {
                    return;
                }
                let mut looked = 0u64;
                for (key, abs) in rs {
                    let mut id = None;
                    loop {
                        if current() != q || *show_hidden.peek() != sh {
                            return;
                        }
                        let Ok(page) = ask::<wire::FindPage>(&call, GitRequest::Find { folder: abs.clone(), query: q.clone(), search: id, show_hidden: sh }).await else { break };
                        if current() != q || *show_hidden.peek() != sh {
                            return;
                        }
                        id = Some(page.search);
                        let with_key = |m: String| if key.is_empty() { m } else { format!("{key}/{m}") };
                        if !page.ignored.is_empty() {
                            found_dim.write().extend(page.ignored.into_iter().map(with_key));
                        }
                        if !page.matches.is_empty() {
                            found.write().extend(page.matches.into_iter().map(|m| if key.is_empty() { m } else { format!("{key}/{m}") }));
                        }
                        finding.set((looked + page.scanned, false));
                        if page.done {
                            looked += page.scanned;
                            break;
                        }
                    }
                }
                if current() == q && *show_hidden.peek() == sh {
                    finding.set((looked, true));
                }
            });
        });
    }
    // Open a folder: its level is loaded the first time.
    let open_dir = {
        let call = call.clone();
        move |p: String| {
            expanded.write().insert(p.clone());
            if levels.peek().contains_key(&p) {
                return;
            }
            let call = call.clone();
            let sh = *show_hidden.peek();
            spawn(async move {
                let rs = roots.peek().clone();
                if let Ok(l) = load_level(&call, &rs, &p, sh).await {
                    if *show_hidden.peek() == sh {
                        levels.write().insert(p, l);
                    }
                }
            });
        }
    };
    // Read the active file the first time it shows.
    {
        let call = call.clone();
        use_effect(move || {
            let Some(p) = active() else { return };
            if bufs.peek().contains_key(&p) {
                return;
            }
            let image = matches!(view_of(&p), View::Image | View::Video);
            bufs.write().insert(p.clone(), Buf { image, ..Buf::default() });
            let call = call.clone();
            let (folder, rel) = split_root(&roots.peek(), &p);
            spawn(async move {
                // A picture is shown from the host's folder route, never read as text; its time on
                // disk tells a change apart.
                if image {
                    let t = ask::<u64>(&call, GitRequest::Stat { folder, path: rel }).await.unwrap_or(0);
                    if let Some(b) = bufs.write().get_mut(&p) {
                        b.mtime = t;
                    }
                    return;
                }
                let got = ask::<FileText>(&call, GitRequest::Read { folder, path: rel }).await;
                let mut w = bufs.write();
                let b = w.entry(p).or_default();
                match got {
                    Ok(f) => {
                        b.text = f.text.clone();
                        b.saved = f.text;
                        b.mtime = f.mtime_ms;
                        b.generation += 1;
                    }
                    Err(e) => b.error = Some(e),
                }
            });
        });
    }
    // A jump to a line (a chat's file link with a line).
    {
        let pane2 = pane.clone();
        use_effect(move || {
            let Some(j) = jump else { return };
            if let Some((p, path, line, _)) = j() {
                if p == pane2 {
                    active.set(Some(path.clone()));
                    if let Some(l) = line {
                        let pane3 = pane2.clone();
                        spawn(async move {
                            crate::clock::sleep_ms(400).await;
                            if let Some(b) = bufs.peek().get(&path) {
                                let start = b.text.split_inclusive('\n').take(l.saturating_sub(1) as usize).map(str::len).sum::<usize>();
                                select_at(&pane3, &b.text, start, start);
                            }
                        });
                    }
                }
            }
        });
    }
    let set_open = {
        let pane = pane.clone();
        let folder = folder.clone();
        move |list: Vec<String>| on_intent.call(ChatIntent::PaneWidget { pane: pane.clone(), kind: Some(WidgetKind::new("code")), folder: Some(folder.clone()), open: Some(list) })
    };
    let open_file = {
        let open = open.clone();
        let set_open = set_open.clone();
        let pane = pane.clone();
        move |p: String| {
            // A PDF opens in the Browser pane, from the folder's file route.
            if p.to_ascii_lowercase().ends_with(".pdf") {
                let (folder, rel) = split_root(&roots.peek(), &p);
                on_intent.call(ChatIntent::OpenInBrowser { url: crate::links::folder_file_url(&folder, &rel), folder: Some(folder), from: Some(pane.clone()) });
                return;
            }
            if !open.contains(&p) {
                let mut l = open.clone();
                l.push(p.clone());
                set_open(l);
            }
            active.set(Some(p));
        }
    };
    let save = {
        let call = call.clone();
        let _folder = folder.clone();
        move || {
            let Some(p) = active.peek().clone() else { return };
            let Some(text) = bufs.peek().get(&p).map(|b| b.text.clone()) else { return };
            let call = call.clone();
            let (folder, rel) = split_root(&roots.peek(), &p);
            spawn(async move {
                match ask::<FileText>(&call, GitRequest::Write { folder, path: rel, text }).await {
                    Ok(f) => {
                        if let Some(b) = bufs.write().get_mut(&p) {
                            b.saved = f.text;
                            b.mtime = f.mtime_ms;
                            b.disk = false;
                            b.error = None;
                        }
                    }
                    Err(e) => {
                        if let Some(b) = bufs.write().get_mut(&p) {
                            b.error = Some(e);
                        }
                    }
                }
            });
        }
    };
    let reload = {
        let call = call.clone();
        let _folder = folder.clone();
        move || {
            let Some(p) = active.peek().clone() else { return };
            let call = call.clone();
            let (folder, rel) = split_root(&roots.peek(), &p);
            spawn(async move {
                if let Ok(f) = ask::<FileText>(&call, GitRequest::Read { folder, path: rel }).await {
                    if let Some(b) = bufs.write().get_mut(&p) {
                        b.text = f.text.clone();
                        b.saved = f.text;
                        b.mtime = f.mtime_ms;
                        b.disk = false;
                        b.generation += 1;
                    }
                }
            });
        }
    };
    let keep_mine = {
        let call = call.clone();
        let _folder = folder.clone();
        move || {
            let Some(p) = active.peek().clone() else { return };
            let call = call.clone();
            let (folder, rel) = split_root(&roots.peek(), &p);
            spawn(async move {
                let t = ask::<u64>(&call, GitRequest::Stat { folder, path: rel }).await.unwrap_or(0);
                if let Some(b) = bufs.write().get_mut(&p) {
                    b.mtime = t;
                    b.disk = false;
                }
            });
        }
    };
    // Git's colour for each changed path, each root's from its own repository.
    let codes: HashMap<String, String> = statuses()
        .iter()
        .flat_map(|(key, s)| {
            s.staged.iter().chain(s.changed.iter()).chain(s.untracked.iter())
                .map(|f| (if key.is_empty() { f.path.clone() } else { format!("{key}/{}", f.path) }, f.code.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    // Each row's heat in the kind chosen, folders summing their files; and the bar's figures.
    let mode = heat_mode();
    let heat_of: HashMap<String, f64> = heats.read().iter().flat_map(|(key, h)| crate::heat::by_path(h, mode, key)).collect();
    let (heat_files, heat_add, heat_rem) = heats.read().values().flat_map(|h| h.files.iter()).fold((0usize, 0u32, 0u32), |(n, a, r), f| match mode {
        crate::heat::HeatMode::CheckIn if f.added + f.removed > 0 => (n + 1, a + f.added, r + f.removed),
        crate::heat::HeatMode::Recent if crate::heat::level(f.recent) > 0.0 => (n + 1, a, r),
        _ => (n, a, r),
    });
    let plural = if heat_files == 1 { "" } else { "s" };
    // A project view starts with each root open.
    if multi {
        let missing: Vec<String> = roots.read().iter().map(|(k, _)| k.clone()).filter(|k| !opened_roots.peek().contains(k)).collect();
        if !missing.is_empty() {
            expanded.write().extend(missing.iter().cloned());
            opened_roots.write().extend(missing);
        }
    }
    let root_names: BTreeSet<String> = if multi { roots.read().iter().map(|(k, _)| k.clone()).collect() } else { BTreeSet::new() };
    let q = filter().trim().to_lowercase();
    // The tree's rows: (depth, name, path, is_dir, git ignores it), each open folder's level under it;
    // a filter lists its matches flat, as the host finds them.
    let found_n = found.read().len();
    let rows: Vec<Row> = if !q.is_empty() {
        let dim = found_dim.read();
        found.read().iter().take(FIND_SHOWN).map(|p| (0, p.trim_end_matches('/').to_owned(), p.trim_end_matches('/').to_owned(), p.ends_with('/'), dim.contains(p))).collect()
    } else {
        let lv = levels.read();
        let ex = expanded();
        let tops: Vec<(String, String)> = if multi { roots.read().iter().map(|(k, _)| (k.clone(), k.clone())).collect() } else { vec![] };
        let mut out = Vec::new();
        if multi {
            for (key, name) in tops {
                out.push((0, name, key.clone(), true, false));
                if ex.contains(&key) {
                    level_rows(&lv, &ex, &key, 1, &mut out);
                }
            }
        } else {
            level_rows(&lv, &ex, "", 0, &mut out);
        }
        out
    };
    // The lines that join each row to its folder; a filter's flat list has none.
    let guides: Vec<Vec<crate::treelines::Guide>> = if q.is_empty() {
        crate::treelines::guides(&rows.iter().map(|r| r.0).collect::<Vec<_>>())
    } else {
        vec![vec![]; rows.len()]
    };
    let changed_dirs: BTreeSet<String> = codes.keys().flat_map(|p| {
        let mut v = Vec::new();
        let mut acc = String::new();
        for part in p.split('/').collect::<Vec<_>>().iter().rev().skip(1).rev() {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            v.push(acc.clone());
        }
        v
    }).collect();
    let act = active();
    let buf = act.as_ref().and_then(|p| bufs.read().get(p).cloned());
    // The editor's text box keeps what it last held when its value changes from outside (another
    // tab's file, a reload); put the file's text in it after each such change.
    {
        let pane_s = pane.clone();
        let want = buf.as_ref().map(|b| b.text.clone());
        use_effect(use_reactive!(|want| {
            if let (Some(w), Some(t)) = (want, textarea_in(&pane_s)) {
                if t.value() != w {
                    t.set_value(&w);
                }
            }
        }));
    }
    let (ln, col) = caret();
    let save_k = save.clone();
    // Safe-Share: in a window that is on the Code view is read only (no typing, no Ctrl S), and every name
    // in its tree and tabs reads by the one rule for paths, in the tree's own shape.
    let ss_on = crate::safeshare::on();
    let full_of = move |p: &str| -> String {
        let (a, r) = split_root(&roots.peek(), p);
        if r.is_empty() { a } else { format!("{}/{r}", a.trim_end_matches('/')) }
    };
    let default_create_target = move || -> String {
        let sel = selected_dir.peek().clone();
        let rs = roots.peek().clone();
        if !multi {
            sel
        } else if !sel.is_empty() {
            sel
        } else {
            rs.first().map(|(k, _)| k.clone()).unwrap_or_default()
        }
    };
    let submit_tree_create = {
        let call = call.clone();
        move || {
            let Some(target) = creating_dir.peek().clone() else { return };
            let name = new_dir_name.peek().trim().to_owned();
            if name.is_empty() {
                create_dir_err.set(Some("Enter a folder name".into()));
                return;
            }
            let rs = roots.peek().clone();
            let (abs, rel) = split_root(&rs, &target);
            if abs.is_empty() {
                create_dir_err.set(Some("No folder selected".into()));
                return;
            }
            create_dir_busy.set(true);
            create_dir_err.set(None);
            let call = call.clone();
            spawn(async move {
                match ask::<String>(&call, GitRequest::CreateDir { folder: abs, parent: rel, name: name.clone() }).await {
                    Ok(_) => {
                        create_dir_busy.set(false);
                        creating_dir.set(None);
                        new_dir_name.set(String::new());
                        create_dir_err.set(None);
                        if name.starts_with('.') && !*show_hidden.peek() {
                            show_hidden.set(true);
                            save_code_hidden(true);
                        }
                        if !target.is_empty() {
                            expanded.write().insert(target.clone());
                        }
                        let sh = *show_hidden.peek();
                        if let Ok(l) = load_level(&call, &rs, &target, sh).await {
                            if *show_hidden.peek() == sh {
                                levels.write().insert(target, l);
                            }
                        }
                    }
                    Err(e) => {
                        create_dir_busy.set(false);
                        create_dir_err.set(Some(e));
                    }
                }
            });
        }
    };
    let top_loaded = if multi {
        roots.read().iter().any(|(k, _)| levels.read().contains_key(k))
    } else {
        levels.read().contains_key("")
    };
    let tree = rsx! {
        div { class: if dock_right() { "code-tree shrink-0 min-h-0 flex flex-col border-raised border-l" } else { "code-tree shrink-0 min-h-0 flex flex-col border-raised border-r" }, style: "width: {tree_w}px",
            "data-dock": if dock_right() { "right" } else { "left" },
            div { class: "flex items-center gap-1 px-2 pt-2",
                span { class: "text-fg-strong font-semibold text-[12px]", "Files" }
                span { class: "ml-auto" }
                if improved {
                    if !ss_on && !roots.read().is_empty() {
                        button {
                            class: "tree-new-folder text-faint hover:text-blue text-[12px] font-semibold px-1 cursor-pointer",
                            r#type: "button",
                            title: "New folder",
                            onclick: move |_| {
                                create_dir_err.set(None);
                                new_dir_name.set(String::new());
                                creating_dir.set(Some(default_create_target()));
                            },
                            "+"
                        }
                    }
                    button {
                        class: if show_hidden() {
                            "tree-hidden-toggle text-blue bg-raised rounded font-mono text-[11px] px-1 cursor-pointer"
                        } else {
                            "tree-hidden-toggle text-faint hover:text-fg font-mono text-[11px] px-1 cursor-pointer"
                        },
                        r#type: "button",
                        "data-show-hidden": if show_hidden() { "yes" } else { "no" },
                        "aria-pressed": if show_hidden() { "true" } else { "false" },
                        title: if show_hidden() { "Hide hidden files and folders" } else { "Show hidden files and folders" },
                        onclick: move |_| {
                            let next = !*show_hidden.peek();
                            show_hidden.set(next);
                            save_code_hidden(next);
                        },
                        ".*"
                    }
                    button {
                        class: "tree-refresh text-faint hover:text-fg text-[12px] px-1 cursor-pointer",
                        r#type: "button",
                        title: "Refresh file tree",
                        onclick: move |_| { *refresh_tick.write() += 1; },
                        "↻"
                    }
                    button {
                        class: "tree-collapse-all text-faint hover:text-fg text-[11px] px-1 cursor-pointer",
                        r#type: "button",
                        title: "Collapse all folders",
                        onclick: move |_| { expanded.write().clear(); },
                        "⊟"
                    }
                }
                button { class: "dock-toggle text-faint hover:text-fg text-[11px] px-1 cursor-pointer", title: "Dock on the other side",
                    onclick: move |_| dock_right.toggle(), if dock_right() { "⇤ left" } else { "right ⇥" } }
                button { class: "tree-collapse text-faint hover:text-fg text-[12px] px-1 cursor-pointer", title: "Fold the file list", onclick: move |_| collapsed.set(true), "«" }
            }
            // File heat's switch and what it covers.
            div { class: "tree-heat-bar flex flex-col gap-1 px-2 pt-1.5",
                crate::heat::HeatSwitch { mode: heat_mode }
                span { class: "heat-summary text-faint text-[11px] whitespace-nowrap truncate", "data-files": "{heat_files}",
                    match (mode, heat_files) {
                        (_, 0) if mode == crate::heat::HeatMode::CheckIn => rsx! { "nothing changed since the check-in" },
                        (_, 0) => rsx! { "no edits in the last few minutes" },
                        (crate::heat::HeatMode::CheckIn, n) => rsx! { "{n} file{plural} · " span { class: "text-green", "+{heat_add}" } " " span { class: "text-red", "−{heat_rem}" } },
                        (_, n) => rsx! { "{n} file{plural} edited in the last few minutes" },
                    }
                }
            }
            if improved {
                div { class: "relative mx-2 my-1.5 flex items-center",
                    input { class: "tree-filter w-full h-7 pl-2 pr-6 rounded-[6px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                        placeholder: "Filter files", value: "{filter}",
                        oninput: move |e| filter.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Escape && !filter.peek().is_empty() {
                                e.prevent_default();
                                e.stop_propagation();
                                filter.set(String::new());
                            }
                        },
                    }
                    if !filter().is_empty() {
                        button {
                            class: "tree-filter-clear absolute right-1.5 text-faint hover:text-fg text-[13px] leading-none cursor-pointer",
                            r#type: "button",
                            title: "Clear filter",
                            onclick: move |_| filter.set(String::new()),
                            "×"
                        }
                    }
                }
            } else {
                input { class: "tree-filter mx-2 my-1.5 h-7 px-2 rounded-[6px] border border-line2 bg-bg text-fg text-[12px] outline-none focus:border-blue",
                    placeholder: "Filter files", value: "{filter}", oninput: move |e| filter.set(e.value()) }
            }
            if improved && !ss_on {
                if let Some(target) = creating_dir() {
                    {
                        let target_label = if target.is_empty() {
                            folder_name(&folder)
                        } else {
                            target.clone()
                        };
                        let mut submit_enter = submit_tree_create.clone();
                        let mut submit_btn = submit_tree_create.clone();
                        rsx! {
                            div { class: "tree-new-folder-box mx-2 mb-1.5 p-1.5 rounded-[6px] border border-blue/60 bg-raised flex flex-col gap-1",
                                span { class: "text-[10.5px] text-faint truncate", title: "{target_label}", "New folder in {target_label}" }
                                div { class: "flex items-center gap-1",
                                    input {
                                        class: "tree-new-folder-input flex-1 min-w-0 h-6 px-1.5 rounded border border-line2 bg-bg text-fg font-mono text-[11.5px] outline-none focus:border-blue",
                                        placeholder: "folder-name",
                                        value: "{new_dir_name}",
                                        onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                        oninput: move |e| { new_dir_name.set(e.value()); create_dir_err.set(None); },
                                        onkeydown: move |e: KeyboardEvent| match e.key() {
                                            Key::Enter => {
                                                e.prevent_default();
                                                e.stop_propagation();
                                                if !*create_dir_busy.peek() {
                                                    submit_enter();
                                                }
                                            }
                                            Key::Escape => {
                                                e.prevent_default();
                                                e.stop_propagation();
                                                creating_dir.set(None);
                                                new_dir_name.set(String::new());
                                                create_dir_err.set(None);
                                            }
                                            _ => {}
                                        },
                                    }
                                    button {
                                        class: "tree-new-folder-submit h-6 px-2 rounded bg-blue text-bg font-semibold text-[11px] cursor-pointer disabled:opacity-50",
                                        r#type: "button",
                                        disabled: create_dir_busy(),
                                        onclick: move |_| submit_btn(),
                                        "Add"
                                    }
                                    button {
                                        class: "tree-new-folder-cancel h-6 px-1.5 rounded border border-line2 text-muted hover:text-fg text-[11px] cursor-pointer",
                                        r#type: "button",
                                        onclick: move |_| {
                                            creating_dir.set(None);
                                            new_dir_name.set(String::new());
                                            create_dir_err.set(None);
                                        },
                                        "×"
                                    }
                                }
                                if let Some(err) = create_dir_err() {
                                    div { class: "tree-new-folder-error text-red text-[11px] leading-snug", "{err}" }
                                }
                            }
                        }
                    }
                }
            }
            // A search's state, with its counts: never a list cut short without saying so.
            if !q.is_empty() {
                {
                    let (looked, done) = finding();
                    rsx! {
                        div { class: "tree-find-status mx-2 mb-1 text-faint text-[11px] leading-snug", "data-done": if done { "yes" } else { "no" }, "data-count": "{found_n}",
                            if done { "{found_n} found in {looked} folders" } else { "Searching… {found_n} found in {looked} folders so far" }
                            if found_n > FIND_SHOWN { " · showing the first {FIND_SHOWN}; type more to narrow" }
                        }
                    }
                }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto pb-2",
                if improved && rows.is_empty() {
                    if !q.is_empty() && finding().1 {
                        div { class: "tree-empty px-3 py-2 text-faint text-[12px]", "No matching files" }
                    } else if q.is_empty() && top_loaded {
                        div { class: "tree-empty px-3 py-2 text-faint text-[12px]", "Empty folder" }
                    }
                }
                for ((d, name, path, is_dir, dimmed), g) in rows.into_iter().zip(guides) {
                    {
                        let g_attr = g.iter().map(|x| x.css()).collect::<Vec<_>>().join(",");
                        let p = path.clone();
                        let p_new = path.clone();
                        let mut open_file = open_file.clone();
                        let mut open_dir = open_dir.clone();
                        let searching = !q.is_empty();
                        let code = codes.get(&path).cloned();
                        // What git ignores is dimmed: it has no git colour and no heat.
                        let tone = match (&code, is_dir && changed_dirs.contains(&path)) {
                            _ if dimmed => "text-muted",
                            (Some(c), _) => code_cls(c),
                            (None, true) => "text-yellow",
                            _ => "text-fg-dim",
                        };
                        let sel = act.as_deref() == Some(path.as_str());
                        let ex = expanded.read().contains(&path);
                        let hot = if dimmed { 0.0 } else { heat_of.get(&path).copied().unwrap_or(0.0) };
                        let (h_lines, h_level) = crate::heat::attrs(hot);
                        let row_dim = if dimmed { " tree-ignored" } else { "" };
                        rsx! {
                            // The row is `relative` and what it draws sits above its own layer: file heat
                            //  goes behind it later, the lines and icons staying as they are.
                            div { key: "{path}", class: if sel { "group tree-row{row_dim} relative flex items-center gap-1 h-[22px] pl-2 pr-2 bg-raised cursor-pointer whitespace-nowrap" } else { "group tree-row{row_dim} relative flex items-center gap-1 h-[22px] pl-2 pr-2 hover:bg-raised cursor-pointer whitespace-nowrap" },
                                "data-path": "{path}", "data-dir": if is_dir { "yes" } else { "no" },
                                "data-ignored": if dimmed { "yes" } else { "no" },
                                "data-guides": "{g_attr}",
                                "data-heat": "{h_lines}", "data-heat-level": "{h_level}",
                                onclick: move |_| {
                                    if is_dir {
                                        selected_dir.set(p.clone());
                                    }
                                    if is_dir && searching {
                                        // A folder found: the tree opens down to it.
                                        let parts: Vec<&str> = p.split('/').collect();
                                        for i in 1..=parts.len() {
                                            open_dir(parts[..i].join("/"));
                                        }
                                        filter.set(String::new());
                                    } else if is_dir {
                                        if expanded.peek().contains(&p) {
                                            expanded.write().remove(&p);
                                        } else {
                                            open_dir(p.clone());
                                        }
                                    } else {
                                        open_file(p.clone());
                                    }
                                },
                                crate::heat::HeatBack { lines: hot }
                                if !g.is_empty() {
                                    span { class: "tree-guides relative z-[1] flex self-stretch shrink-0",
                                        for x in g.iter() {
                                            span { class: "tree-guide {x.css()}" }
                                        }
                                    }
                                }
                                span { class: "relative z-[1] w-3 shrink-0 text-ghost text-[10px]", if is_dir { if ex { "▾" } else { "▸" } } else { "" } }
                                if d == 0 && root_names.contains(&path) {
                                    span { class: "tree-root relative z-[1] inline-flex items-center gap-1 font-semibold text-[12px] truncate text-fg-strong", "data-root": "{path}",
                                        span { class: "tree-icon text-blue flex", "data-icon": "folder", super::FolderIcon { size: 14 } }
                                        "{crate::safeshare::name(&full_of(&path), &name, false)}"
                                    }
                                } else {
                                    TreeIcon { name: name.clone(), is_dir }
                                    span { class: "tree-name relative z-[1] font-mono text-[12px] truncate {tone}", "{crate::safeshare::name(&full_of(&path), &name, !is_dir)}" }
                                }
                                if improved && is_dir && !ss_on && !searching {
                                    button {
                                        class: "tree-row-new-folder relative z-[1] ml-auto opacity-0 group-hover:opacity-100 focus:opacity-100 text-faint hover:text-blue text-[12px] font-semibold px-1 cursor-pointer",
                                        r#type: "button",
                                        title: "New folder in {name}",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            selected_dir.set(p_new.clone());
                                            create_dir_err.set(None);
                                            new_dir_name.set(String::new());
                                            creating_dir.set(Some(p_new.clone()));
                                        },
                                        "+"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    let handle = rsx! {
        div { class: "tree-resize w-1 shrink-0 cursor-col-resize hover:bg-blue/60",
            onmousedown: move |e: MouseEvent| { e.prevent_default(); dragging.set(Some((e.client_coordinates().x, *tree_w.peek()))); } }
    };
    if multi && roots.read().is_empty() {
        return rsx! { div { class: "code-widget flex-1 grid place-items-center text-faint text-[12.5px]", "This tab's project has no folders yet: add one, and it shows here." } };
    }
    rsx! {
        div { class: "code-widget relative flex-1 min-h-0 flex outline-none", tabindex: "-1", "data-roots": "{roots.read().len()}",
            onmousemove: move |e: MouseEvent| {
                if let Some((x0, w0)) = *dragging.peek() {
                    let dx = e.client_coordinates().x - x0;
                    let w = if *dock_right.peek() { w0 - dx } else { w0 + dx };
                    tree_w.set(w.clamp(140.0, 520.0));
                }
            },
            onmouseup: move |_| dragging.set(None),
            onmouseleave: move |_| dragging.set(None),
            onkeydown: move |e: KeyboardEvent| {
                let m = e.modifiers();
                if e.key() == Key::Escape && (find.peek().is_some() || goto.peek().is_some()) {
                    e.stop_propagation();
                    find.set(None);
                    goto.set(None);
                }
                if m.ctrl() || m.meta() {
                    match e.code() {
                        Code::KeyS => { e.prevent_default(); e.stop_propagation(); if !crate::safeshare::on() { save_k(); } }
                        Code::KeyF => { e.prevent_default(); e.stop_propagation(); find.set(Some(String::new())); }
                        Code::KeyG => { e.prevent_default(); e.stop_propagation(); goto.set(Some(String::new())); }
                        _ => {}
                    }
                }
            },
            if !collapsed() && !dock_right() { {tree.clone()} {handle.clone()} }
            if collapsed() && !dock_right() {
                button { class: "tree-expand shrink-0 w-6 border-r border-raised text-faint hover:text-fg cursor-pointer", title: "Show the file list", onclick: move |_| collapsed.set(false), "»" }
            }
            div { class: "flex-1 min-w-0 min-h-0 flex flex-col",
                // Tabs.
                div { class: "code-tabs h-9 shrink-0 flex items-end gap-0.5 px-2 border-b border-raised overflow-x-auto",
                    for p in open.iter() {
                        {
                            let p1 = p.clone();
                            let p2 = p.clone();
                            let on = act.as_deref() == Some(p.as_str());
                            let dirty = bufs.read().get(p).is_some_and(|b| b.text != b.saved);
                            let open_now = open.clone();
                            let set_open = set_open.clone();
                            rsx! {
                                div { key: "{p}", class: if on { "code-tab flex items-center gap-1.5 h-8 px-3 rounded-t-[7px] bg-panel border border-b-0 border-line2 text-fg-strong font-mono text-[12px] cursor-pointer whitespace-nowrap" } else { "code-tab flex items-center gap-1.5 h-8 px-3 text-muted font-mono text-[12px] cursor-pointer whitespace-nowrap hover:text-fg" },
                                    "data-path": "{p}", "data-dirty": if dirty { "yes" } else { "no" },
                                    onclick: move |_| active.set(Some(p1.clone())),
                                    match view_of(p) {
                                        View::Markdown => rsx! { span { class: "tab-kind shrink-0 h-[15px] px-[3px] rounded-[3px] bg-blue/80 text-bg text-[9px] font-bold leading-[15px] font-sans", "M↓" } },
                                        View::Image | View::Svg => rsx! { span { class: "tab-kind shrink-0 h-[15px] px-[3px] rounded-[3px] bg-purple/80 text-bg text-[9px] font-bold leading-[15px] font-sans", "IMG" } },
                                        View::Video => rsx! { span { class: "tab-kind shrink-0 h-[15px] px-[3px] rounded-[3px] bg-purple/80 text-bg text-[9px] font-bold leading-[15px] font-sans", if super::video::is_sound(p) { "SND" } else { "VID" } } },
                                        View::Text => rsx! {},
                                    }
                                    "{crate::safeshare::name(&full_of(p), &tab_name(p), true)}"
                                    if dirty { span { class: "unsaved-dot size-[7px] rounded-full bg-fg", title: "unsaved changes" } }
                                    span { class: "tab-close text-ghost hover:text-fg", title: "Close",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            let l: Vec<String> = open_now.iter().filter(|x| **x != p2).cloned().collect();
                                            if active.peek().as_deref() == Some(p2.as_str()) { active.set(l.last().cloned()); }
                                            bufs.write().remove(&p2);
                                            set_open(l);
                                        },
                                        "×"
                                    }
                                }
                            }
                        }
                    }
                }
                if let (Some(p), Some(b)) = (act.clone(), buf.clone()) {
                    if b.disk {
                        div { class: "disk-bar flex items-center gap-2 px-3 py-1.5 bg-gate border-b border-gate-edge text-[12px] text-yellow",
                            span { class: "size-2 rounded-full bg-yellow" }
                            span { class: "font-mono truncate min-w-0 hidden @[560px]:inline", if ss_on { "{crate::safeshare::path(&full_of(&p), true)}" } else { "{p}" } }
                            span { class: "whitespace-nowrap", "changed on disk" if b.text != b.saved { " — unsaved changes here" } }
                            span { class: "ml-auto" }
                            button { class: "disk-reload shrink-0 h-6 px-2.5 rounded-md bg-yellow text-bg text-[11.5px] font-semibold cursor-pointer whitespace-nowrap", onclick: { let r = reload.clone(); move |_| r() }, "Reload" }
                            button { class: "disk-keep shrink-0 h-6 px-2.5 rounded-md border border-line2 text-fg text-[11.5px] cursor-pointer whitespace-nowrap", onclick: { let k = keep_mine.clone(); move |_| k() }, "Keep mine" }
                        }
                    }
                    if let Some(e) = b.error.clone().filter(|e| !e.ends_with("is a binary file")) {
                        div { class: "code-error px-3 py-1.5 text-red text-[12px] border-b border-raised", "{e}" }
                    }
                    if let Some(q) = find() {
                        {
                            let pane_f = pane.clone();
                            let text = b.text.clone();
                            rsx! {
                                div { class: "find-bar flex items-center gap-2 px-3 py-1 border-b border-raised text-[12px]",
                                    span { class: "text-faint", "Find" }
                                    input { class: "find-input h-6 px-2 rounded-[5px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue w-[260px]",
                                        value: "{q}", autofocus: true,
                                        onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                        oninput: move |e| find.set(Some(e.value())),
                                        onkeydown: move |e: KeyboardEvent| {
                                            if e.key() == Key::Escape { find.set(None); }
                                            if e.key() == Key::Enter {
                                                e.prevent_default();
                                                let q = find.peek().clone().unwrap_or_default();
                                                if q.is_empty() { return; }
                                                let from = textarea_in(&pane_f).and_then(|t| t.selection_end().ok().flatten()).map(|u| {
                                                    // UTF-16 units back to bytes.
                                                    let mut units = 0u32;
                                                    let mut byte = text.len();
                                                    for (i, ch) in text.char_indices() { if units >= u { byte = i; break; } units += ch.len_utf16() as u32; }
                                                    byte
                                                }).unwrap_or(0);
                                                let back = e.modifiers().shift();
                                                let hit = if back { text[..from.saturating_sub(q.len())].rfind(&q).or_else(|| text.rfind(&q)) } else { text[from.min(text.len())..].find(&q).map(|i| i + from).or_else(|| text.find(&q)) };
                                                if let Some(i) = hit { select_at(&pane_f, &text, i, i + q.len()); let _ = &e; }
                                            }
                                        },
                                    }
                                    span { class: "hidden @[700px]:inline text-faint whitespace-nowrap", "Enter next · Shift Enter previous · Esc close" }
                                }
                            }
                        }
                    }
                    if let Some(q) = goto() {
                        {
                            let pane_g = pane.clone();
                            let text = b.text.clone();
                            rsx! {
                                div { class: "goto-bar flex items-center gap-2 px-3 py-1 border-b border-raised text-[12px]",
                                    span { class: "text-faint", "Go to line" }
                                    input { class: "goto-input h-6 w-[90px] px-2 rounded-[5px] border border-line2 bg-bg text-fg font-mono text-[12px] outline-none focus:border-blue",
                                        value: "{q}",
                                        onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                                        oninput: move |e| goto.set(Some(e.value())),
                                        onkeydown: move |e: KeyboardEvent| {
                                            if e.key() == Key::Escape { goto.set(None); }
                                            if e.key() == Key::Enter {
                                                e.prevent_default();
                                                let n: usize = goto.peek().clone().unwrap_or_default().trim().parse().unwrap_or(1);
                                                let start = text.split_inclusive('\n').take(n.saturating_sub(1)).map(str::len).sum::<usize>();
                                                goto.set(None);
                                                select_at(&pane_g, &text, start, start);
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                    {
                        let kind = view_of(&p);
                        let rs = roots.read().clone();
                        let (abs_folder, rel) = split_root(&rs, &p);
                        let key = tree_key(&rs, &p);
                        // A chat's picture is the host's kept copy; any other, the folder's file.
                        let url = match p.strip_prefix(wire::shows::CHAT_PICTURE) {
                            Some(f) => format!("{}/{f}", wire::IMAGES_PATH),
                            None => format!("{}?v={}", crate::links::folder_file_url(&abs_folder, &rel), b.mtime),
                        };
                        let binary = b.error.as_deref().is_some_and(|e| e.ends_with("is a binary file"));
                        let show_image = kind == View::Image || (kind == View::Svg && !svg_text());
                        let show_page = kind == View::Markdown && !md_text() && !binary;
                        let seg = |on: bool| if on { "view-seg h-6 px-2.5 rounded-[5px] bg-raised text-fg-strong cursor-pointer" } else { "view-seg h-6 px-2.5 rounded-[5px] text-muted cursor-pointer hover:text-fg" };
                        // A step to the folder's next or previous picture takes this tab's place.
                        let step_from = {
                            let (open, set_open, from) = (open.clone(), set_open.clone(), p.clone());
                            move |to: String| {
                                let mut l: Vec<String> = Vec::new();
                                for x in &open {
                                    let x = if *x == from { to.clone() } else { x.clone() };
                                    if !l.contains(&x) {
                                        l.push(x);
                                    }
                                }
                                if !l.contains(&to) {
                                    l.push(to.clone());
                                }
                                set_open(l);
                                active.set(Some(to));
                            }
                        };
                        let html = if show_page {
                            let (f1, f2, k1, base1, base2) = (abs_folder.clone(), abs_folder.clone(), key.clone(), rel.clone(), rel.clone());
                            let link = move |raw: &str| -> Option<crate::markdown::FileTarget> {
                                let r = crate::links::in_folder(&f1, &base1, raw)?;
                                let tree = if k1.is_empty() { r.clone() } else { format!("{k1}/{r}") };
                                Some((crate::link::auth_asset_url(&crate::links::folder_file_url(&f1, &r)), tree, format!("{}/{r}", f1.trim_end_matches('/'))))
                            };
                            let image = move |raw: &str| -> Option<String> {
                                crate::links::in_folder(&f2, &base2, raw).map(|r| crate::link::auth_asset_url(&crate::links::folder_file_url(&f2, &r)))
                            };
                            crate::markdown::to_html_page(&b.text, &link, &image)
                        } else {
                            String::new()
                        };
                        let open_from_page = open_file.clone();
                        rsx! {
                            if kind != View::Text && kind != View::Video && !binary && !show_image {
                                div { class: "code-viewbar h-10 shrink-0 flex items-center gap-2 px-3 border-b border-raised text-[12px]", "data-kind": "{kind:?}",
                                    if kind == View::Markdown {
                                        div { class: "view-switch inline-flex p-0.5 rounded-[7px] border border-line2", "data-name": "md-view",
                                            button { class: seg(!md_text()), "data-view": "formatted", onclick: move |_| { md_text.set(false); keep_md_choice(false); }, "Formatted" }
                                            button { class: seg(md_text()), "data-view": "text", onclick: move |_| { md_text.set(true); keep_md_choice(true); }, "Text" }
                                        }
                                    }
                                    if kind == View::Svg {
                                        div { class: "view-switch inline-flex p-0.5 rounded-[7px] border border-line2", "data-name": "svg-view",
                                            button { class: seg(!svg_text()), "data-view": "image", onclick: move |_| svg_text.set(false), "Image" }
                                            button { class: seg(svg_text()), "data-view": "text", onclick: move |_| svg_text.set(true), "Text" }
                                        }
                                    }
                                }
                            }
                            if kind == View::Video {
                                for k in std::iter::once(p.clone()) {
                                    super::video::VideoView { key: "{k}", path: k.clone(), url: url.clone(), rel: rel.clone(),
                                        abs: format!("{}/{rel}", abs_folder.trim_end_matches('/')), on_intent }
                                }
                            } else if binary {
                                div { class: "code-binary flex-1 flex flex-col items-center justify-center gap-3 text-faint text-[12.5px]",
                                    span { "{rel} is a binary file" }
                                    button { class: "open-in-editor h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                        onclick: { let a = format!("{}/{rel}", abs_folder.trim_end_matches('/')); move |_| on_intent.call(ChatIntent::OpenInEditor { path: a.clone() }) },
                                        "Open in your editor"
                                    }
                                }
                            } else if show_image {
                                for k in std::iter::once(p.clone()) {
                                    ImageView { key: "{k}", pane: pane.clone(), path: k.clone(), url: url.clone(), rel: rel.clone(), roots: rs.clone(),
                                        on_step: step_from.clone(),
                                        if kind == View::Svg {
                                            div { class: "view-switch inline-flex p-0.5 rounded-[7px] border border-line2", "data-name": "svg-view",
                                                button { class: seg(!svg_text()), "data-view": "image", onclick: move |_| svg_text.set(false), "Image" }
                                                button { class: seg(svg_text()), "data-view": "text", onclick: move |_| svg_text.set(true), "Text" }
                                            }
                                        }
                                    }
                                }
                            } else if show_page {
                                MdPageWithImageCopy {
                                    html,
                                    on_intent,
                                    open_from_page: EventHandler::new(move |r: String| {
                                        let mut o = open_from_page.clone();
                                        o(r);
                                    }),
                                }
                            } else {
                            div { class: "code-editor flex-1 min-h-0 flex flex-col",
                                onkeyup: {
                                    let pane_c = pane.clone();
                                    let text = b.text.clone();
                                    move |_| {
                                        if let Some(t) = textarea_in(&pane_c) {
                                            let u = t.selection_start().ok().flatten().unwrap_or(0);
                                            let mut units = 0u32;
                                            let (mut line, mut c) = (1usize, 1usize);
                                            for ch in text.chars() { if units >= u { break; } units += ch.len_utf16() as u32; if ch == '\n' { line += 1; c = 1; } else { c += 1; } }
                                            caret.set((line, c));
                                        }
                                    }
                                },
                                if ss_on {
                                    // Read only while Safe-Share is on: the file as this window may draw it.
                                    pre { class: "code-readonly code-surface flex-1 min-h-0 overflow-auto m-0 px-4 py-2 font-mono text-[12.5px] leading-[20px] text-fg whitespace-pre", "data-ss-readonly": "yes",
                                        crate::safeshare::Masked { text: b.text.clone() }
                                    }
                                } else {
                                {
                                    let code_theme = try_use_context::<crate::prefs::PrefsCtx>()
                                        .map(|p| crate::palettes::code_theme_for(p.state.read().settings.appearance.colours))
                                        .unwrap_or(Theme::TOKYO_NIGHT);
                                    rsx! {
                                        CodeEditor {
                                            key: "{p}-{b.generation}",
                                            value: b.text.clone(),
                                            language: language_of(&p),
                                            theme: code_theme,
                                            class: "code-surface flex-1 min-h-0 !rounded-none text-[12.5px] [--dxc-editor-font-size:12.5px] [--dxc-editor-line-height:20px]",
                                            aria_label: "{p}",
                                            oninput: {
                                                let p = p.clone();
                                                move |v: String| { if let Some(x) = bufs.write().get_mut(&p) { x.text = v; } }
                                            },
                                        }
                                    }
                                }
                                }
                            }
                            }
                            if show_image {
                            } else if show_page || binary {
                                div { class: "code-status h-6 shrink-0 flex items-center gap-3 px-3 border-t border-raised text-faint text-[11px] whitespace-nowrap overflow-hidden",
                                    span { if binary { "Binary" } else { "Markdown" } }
                                    span { class: "ml-auto" }
                                    if show_page { span { class: "hidden @[700px]:inline whitespace-nowrap", "Text to change it" } }
                                }
                            } else {
                            div { class: "code-status h-6 shrink-0 flex items-center gap-3 px-3 border-t border-raised text-faint text-[11px] whitespace-nowrap overflow-hidden",
                                span { class: "code-caret", "Ln {ln}, Col {col}" }
                                span { "{language_name(&p)}" }
                                if ss_on {
                                    span { class: "code-ss-readonly text-purple", "read only while Privacy mode is on in this window" }
                                }
                                span { class: "ml-auto" }
                                span { class: "hidden @[700px]:inline whitespace-nowrap", span { class: "kbd", "Ctrl F" } " find" }
                                span { class: "hidden @[700px]:inline whitespace-nowrap", span { class: "kbd", "Ctrl G" } " line" }
                                span { class: "hidden @[700px]:inline whitespace-nowrap", span { class: "kbd", "Ctrl S" } " save" }
                            }
                            }
                        }
                    }
                } else {
                    div { class: "flex-1 grid place-items-center text-faint text-[12.5px]", "Pick a file in the list." }
                }
            }
            if collapsed() && dock_right() {
                button { class: "tree-expand shrink-0 w-6 border-l border-raised text-faint hover:text-fg cursor-pointer", title: "Show the file list", onclick: move |_| collapsed.set(false), "«" }
            }
            if !collapsed() && dock_right() { {handle} {tree} }
        }
    }
}

/// The picture view's zoom limits: 5% to 1600%.
const ZOOM_MIN: f64 = 0.05;
const ZOOM_MAX: f64 = 16.0;

/// A picture's offset from the pane's middle, kept so it never leaves empty pane past an edge: a
/// side smaller than the pane stays centred; a larger one stops where its edge meets the pane's.
fn pan_clamp(p: f64, shown: f64, pane: f64) -> f64 {
    if shown <= pane { 0.0 } else { p.clamp(-(shown - pane) / 2.0, (shown - pane) / 2.0) }
}

/// Zoom from `s` to `s2` about the point `m` (from the pane's middle): the offset that keeps the
/// picture's point under `m` where it is.
fn zoom_about(p: f64, m: f64, s: f64, s2: f64) -> f64 {
    m - (m - p) * s2 / s
}

/// Code's picture view: fitted to the pane, the wheel (and a trackpad's pinch)
/// zooms toward the mouse, a drag pans, a double-click fits (or, fitted, goes to Actual size at the
/// point), + − 0 1, and Left / Right (or ‹ ›) step through the folder's pictures in the tree's order.
/// Its state is its own; the parent mounts one per picture.
///
/// The same view is the viewer over a chat: with `on_close`, it steps through `steps`
/// (the chat's pictures; `path` is one of them), shows `rel` as the picture's name in a small bar with
/// Open in Code (`on_code`, dimmed with `code_off`'s words when absent) and Close; Esc, or a click
/// outside the picture, closes it.
#[component]
pub(crate) fn ImageView(
    pane: String,
    path: String,
    url: String,
    rel: String,
    roots: Vec<(String, String)>,
    on_step: EventHandler<String>,
    #[props(default)] steps: Option<Vec<String>>,
    #[props(default)] on_close: Option<EventHandler<()>>,
    #[props(default)] on_code: Option<EventHandler<()>>,
    #[props(default)] code_off: Option<String>,
    // Over a chat: the chat's shown name, for the bar's "Viewing a picture from …".
    #[props(default)] chat: String,
    children: Element,
) -> Element {
    let over = on_close.is_some();
    let call = use_context::<GitCall>();
    // None: fitted. The pan is the picture's middle from the pane's, in screen pixels.
    let mut zoom = use_signal(|| None::<f64>);
    let mut pan = use_signal(|| (0.0f64, 0.0f64));
    let mut nat = use_signal(|| None::<(u32, u32)>);
    let mut bytes = use_signal(|| None::<u64>);
    let mut boxsz = use_signal(|| (0.0f64, 0.0f64));
    let mut drag = use_signal(|| None::<(f64, f64, f64, f64)>);
    // Over a chat: where a press began, and whether it was outside the picture (a click there closes).
    let mut press = use_signal(|| None::<(f64, f64, bool)>);
    // The folder's pictures, in the tree's order.
    let mut sibs = use_signal(Vec::<String>::new);
    // A chat's picture: its steps are the chat's pictures in the thread's order, and the status
    // line names the chat.
    let chat_pic = path.strip_prefix(wire::shows::CHAT_PICTURE).map(str::to_owned);
    let pctx = try_use_context::<super::PaneCtx>();
    let chat_steps: Option<(String, Vec<String>)> = chat_pic.as_ref().and_then(|f| {
        let sdir = f.split('/').next().unwrap_or("");
        let idx = pctx.as_ref()?.log_index.read();
        let log = idx.iter().find(|(sid, _)| wire::shows::session_dir(sid.0.as_ref()) == sdir).map(|(_, l)| *l)?;
        let _ = log.rows.read();
        let name = log.entry.read().shown_name();
        Some((name, log.pictures().into_iter().map(|i| format!("{}{}", wire::shows::CHAT_PICTURE, i.file)).collect()))
    });
    {
        let (call, roots, path) = (call.clone(), roots.clone(), path.clone());
        let given = steps.is_some();
        use_future(move || {
            let (call, roots, path) = (call.clone(), roots.clone(), path.clone());
            async move {
                if given || path.starts_with(wire::shows::CHAT_PICTURE) {
                    return;
                }
                let dir = path.rsplit_once('/').map(|(d, _)| d.to_owned()).unwrap_or_default();
                if let Ok(l) = load_level(&call, &roots, &dir, false).await {
                    let pics: Vec<String> = l.into_iter()
                        .filter(|e| !e.dir && matches!(view_of(&e.name), View::Image | View::Svg))
                        .map(|e| if dir.is_empty() { e.name } else { format!("{dir}/{}", e.name) })
                        .collect();
                    sibs.set(pics);
                }
            }
        });
    }
    // Over a chat, its own canvas: the pane is a chat's, with no Code view in it.
    let scope = if over { format!("[data-pane='{pane}'] .pic-overlay") } else { format!("[data-pane='{pane}']") };
    let canvas_sel = format!("{scope} .code-image");
    let canvas = {
        let sel = canvas_sel.clone();
        move || web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(&sel).ok().flatten())
    };
    let (bw, bh) = boxsz();
    let fit = nat().map(|(w, h)| (((bw - 32.0) / w as f64).min((bh - 32.0) / h as f64)).clamp(0.01, 1.0)).unwrap_or(1.0);
    let scale = zoom().unwrap_or(fit);
    let (nw, nh) = nat().map(|(w, h)| (w as f64, h as f64)).unwrap_or((0.0, 0.0));
    let (dw, dh) = (nw * scale, nh * scale);
    let (px, py) = pan();
    let (px, py) = (pan_clamp(px, dw, bw), pan_clamp(py, dh, bh));
    let pct = (scale * 100.0).round() as u32;
    let movable = dw > bw + 0.5 || dh > bh + 0.5;
    // Zoom to `s2` about a point given from the pane's middle (the middle itself for keys and buttons).
    let mut zoom_to = move |s2: f64, mx: f64, my: f64| {
        let (bw, bh) = *boxsz.peek();
        let s = zoom.peek().unwrap_or(fit);
        let s2 = s2.clamp(ZOOM_MIN, ZOOM_MAX);
        let (px, py) = *pan.peek();
        let (px, py) = (pan_clamp(px, nw * s, bw), pan_clamp(py, nh * s, bh));
        pan.set((pan_clamp(zoom_about(px, mx, s, s2), nw * s2, bw), pan_clamp(zoom_about(py, my, s, s2), nh * s2, bh)));
        zoom.set(Some(s2));
    };
    let mut fit_now = move || {
        zoom.set(None);
        pan.set((0.0, 0.0));
    };
    let list = steps.clone().or_else(|| chat_steps.as_ref().map(|c| c.1.clone())).unwrap_or_else(|| sibs());
    let at = list.iter().position(|p| *p == path);
    let prev = at.and_then(|i| i.checked_sub(1)).and_then(|i| list.get(i).cloned());
    let next = at.and_then(|i| list.get(i + 1).cloned());
    let count = match at {
        Some(i) if over => (list.len() > 1).then(|| format!("{} of {}", i + 1, list.len())),
        Some(i) if chat_steps.is_some() => Some(format!("picture {} of {}", i + 1, list.len())),
        Some(i) if list.len() > 1 => Some(format!("{} of {}", i + 1, list.len())),
        _ => None,
    };
    let rel = match &chat_steps { Some((name, _)) if !over => name.clone(), _ => rel };
    let seg = |on: bool| if on { "view-seg h-6 px-2.5 rounded-[5px] bg-raised text-fg-strong cursor-pointer" } else { "view-seg h-6 px-2.5 rounded-[5px] text-muted cursor-pointer hover:text-fg" };
    let (prev_k, next_k, prev_b, next_b) = (prev.clone(), next.clone(), prev.clone(), next.clone());
    let cursor = if drag().is_some() { "grabbing" } else if movable { "grab" } else { "default" };
    let rendering = if scale > 2.0 { "pixelated" } else { "auto" };
    let img_sel = format!("{scope} .code-img");
    let url_img = url.clone();
    // The picture's pixels once it has loaded, and its size on disk.
    let loaded = move || {
        use wasm_bindgen::JsCast;
        let el = web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(&img_sel).ok().flatten())
            .and_then(|e| e.dyn_into::<web_sys::HtmlImageElement>().ok())
            .filter(|i| i.complete() && i.natural_width() > 0);
        let Some(i) = el else { return };
        let got = Some((i.natural_width(), i.natural_height()));
        if *nat.peek() != got {
            nat.set(got);
        }
        let u = url_img.clone();
        spawn(async move {
            if let Some(n) = bytes_at(&u).await {
                bytes.set(Some(n));
            }
        });
    };
    // The picture's place in the canvas, for a press outside it.
    let (il, it) = (bw / 2.0 + px - dw / 2.0, bh / 2.0 + py - dh / 2.0);
    // Every property in both, since a style change keeps any property the new one leaves out.
    // Shown once both its pixels and the pane's size are known (never a frame at 1%).
    let img_style = if nat().is_some() && bw > 0.0 {
        format!("position: absolute; left: {}px; top: {}px; width: {}px; height: {}px; max-width: none; max-height: none; opacity: 1; image-rendering: {rendering}",
            bw / 2.0 + px - dw / 2.0, bh / 2.0 + py - dh / 2.0, dw, dh)
    } else {
        "position: absolute; left: 0px; top: 0px; width: auto; height: auto; max-width: 100%; max-height: 100%; opacity: 0; image-rendering: auto".to_owned()
    };
    let side = "img-step absolute top-1/2 -translate-y-1/2 size-9 grid place-items-center rounded-full bg-bg/70 border border-line2 text-fg text-[20px] leading-none cursor-pointer opacity-0 group-hover:opacity-100 focus-visible:opacity-100 transition-opacity hover:border-blue";
    let side_word = if over || chat_pic.is_some() { "chat's" } else { "folder's" };
    let copy_status = use_signal(super::image_copy::CopyStatus::default);
    let img_menu = try_use_context::<super::image_copy::ImageMenuCtx>();
    let url_bar = url.clone();
    let url_key = url.clone();
    let url_menu = url.clone();
    let url_pane = url.clone();
    let cur_copy = copy_status();
    let copy_label = cur_copy.label();
    let copy_is_copied = cur_copy.is_copied();
    let copy_failed = cur_copy.failed_reason().map(str::to_owned);
    let copy_btn_cls = if copy_is_copied {
        "border-green/60 bg-green/15 text-green"
    } else if copy_failed.is_some() {
        "border-red/60 bg-red/10 text-red"
    } else {
        "border-line2 bg-card text-fg hover:border-blue"
    };
    let copy_btn_title = copy_failed.unwrap_or_else(|| "Copy image to clipboard (Ctrl+C)".to_owned());
    rsx! {
        if over {
            super::picture_overlay::ViewerBar { kind: "picture", glyph: "image", chat: chat.clone(),
                on_close: move |_| { if let Some(h) = on_close { h.call(()) } },
                on_code,
                code_class: "pic-open-code",
                code_title: if on_code.is_some() { "Open it in Code beside the chat".to_owned() } else { code_off.clone().unwrap_or_else(|| "Code can't show this picture".into()) },
                on_copy: EventHandler::new(move |_: ()| {
                    super::image_copy::trigger_copy_image(url_bar.clone(), copy_status);
                }),
                copy_status: Some(cur_copy.clone()),
                span { class: "pic-name truncate min-w-0 text-fg-dim", title: "{crate::safeshare::name(&rel, &rel, true)}", "{crate::safeshare::name(&rel, &rel, true)}" }
                if let Some(c) = count.clone() { span { class: "img-count tabular-nums shrink-0", "{c}" } }
                if let Some((w, h)) = nat() { span { class: "img-px tabular-nums shrink-0", "{w} × {h}" } }
                if let Some(n) = bytes() { span { class: "img-bytes tabular-nums shrink-0 hidden @[420px]:inline", "{size_words(n)}" } }
                span { class: "zoom-pct tabular-nums shrink-0 hidden @[520px]:inline", "{pct}%" }
            }
        } else {
        div { class: "code-viewbar h-10 shrink-0 flex items-center gap-2 px-3 border-b border-raised text-[12px]", "data-kind": "{view_of(&path):?}",
            {children}
            div { class: "zoom-mode inline-flex p-0.5 rounded-[7px] border border-line2",
                button { class: seg(zoom().is_none()), "data-zoom": "fit", title: "The whole picture in the pane (0)", onclick: move |_| fit_now(), "Fit" }
                button { class: seg(zoom() == Some(1.0)), "data-zoom": "actual", title: "Pixel for pixel (1)", onclick: move |_| zoom_to(1.0, 0.0, 0.0), "Actual size" }
            }
            button {
                r#type: "button",
                class: "pic-copy h-6 px-2 inline-flex items-center gap-1 rounded-[6px] border text-[11.5px] cursor-pointer {copy_btn_cls}",
                "data-copied": if copy_is_copied { "yes" } else { "no" },
                title: "{copy_btn_title}",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    super::image_copy::trigger_copy_image(url_pane.clone(), copy_status);
                },
                span { class: "flex", super::CopyIcon {} }
                span { "{copy_label}" }
            }
            span { class: "ml-auto" }
            button { class: "zoom-out size-6 grid place-items-center rounded-[6px] border border-line2 text-fg-dim cursor-pointer hover:text-fg", title: "Smaller (−)",
                onclick: move |_| zoom_to(scale / 1.25, 0.0, 0.0), "−" }
            span { class: "zoom-pct w-12 text-center text-fg text-[12px] tabular-nums", "{pct}%" }
            button { class: "zoom-in size-6 grid place-items-center rounded-[6px] border border-line2 text-fg-dim cursor-pointer hover:text-fg", title: "Larger (+)",
                onclick: move |_| zoom_to(scale * 1.25, 0.0, 0.0), "+" }
        }
        }
        div { class: "code-image code-image-canvas group relative flex-1 min-h-0 overflow-clip outline-none select-none touch-none",
            tabindex: "0", "data-path": "{path}", "data-box": "{bw:.0}x{bh:.0}", "data-pan": "{px:.0},{py:.0}", "data-fit": if zoom().is_none() { "yes" } else { "no" }, style: "cursor: {cursor}",
            "aria-label": if over { format!("{rel}: wheel zooms, drag pans, double-click fits, ← → the {side_word} pictures, Esc closes") } else { rel.clone() },
            onmounted: {
                let mut loaded = loaded.clone();
                move |e: MountedEvent| {
                    // A picture the page already holds (a chat's thumbnail) may have loaded before
                    // its load event was listened for: read it as the view is put in the page too.
                    loaded();
                    async move {
                        // Focused on opening (its keys work at once), unless you are typing somewhere. Over a
                        // chat it is always focused: it covers the message box.
                        let typing = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element())
                            .is_some_and(|a| matches!(a.tag_name().as_str(), "INPUT" | "TEXTAREA") || a.get_attribute("contenteditable").is_some());
                        if over || !typing {
                            let _ = e.set_focus(true).await;
                        }
                        // Its size at once, before the first resize report.
                        if let Ok(r) = e.get_client_rect().await {
                            if *boxsz.peek() == (0.0, 0.0) && r.width() > 0.0 {
                                boxsz.set((r.width(), r.height()));
                            }
                        }
                    }
                }
            },
            onresize: move |e: ResizeEvent| {
                if let Ok(sz) = e.get_border_box_size() {
                    if (sz.width, sz.height) != *boxsz.peek() {
                        boxsz.set((sz.width, sz.height));
                    }
                }
            },
            onwheel: {
                let canvas = canvas.clone();
                move |e: WheelEvent| {
                    e.prevent_default();
                    let d = e.delta();
                    let dy = match d {
                        dioxus::html::geometry::WheelDelta::Pixels(v) => v.y,
                        dioxus::html::geometry::WheelDelta::Lines(v) => v.y * 40.0,
                        dioxus::html::geometry::WheelDelta::Pages(v) => v.y * 800.0,
                    };
                    if dy == 0.0 || nat.peek().is_none() {
                        return;
                    }
                    let Some(c) = canvas() else { return };
                    let r = c.get_bounding_client_rect();
                    let pt = e.client_coordinates();
                    let s = zoom.peek().unwrap_or(fit);
                    zoom_to(s * (-dy * 0.0015).exp(), pt.x - r.left() - r.width() / 2.0, pt.y - r.top() - r.height() / 2.0);
                }
            },
            onpointerdown: {
                let canvas = canvas.clone();
                move |e: PointerEvent| {
                    if e.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) {
                        return;
                    }
                    let pt = e.client_coordinates();
                    if let Some(c) = canvas() {
                        let _ = c.set_pointer_capture(e.pointer_id());
                        if over {
                            let r = c.get_bounding_client_rect();
                            let (x, y) = (pt.x - r.left(), pt.y - r.top());
                            let out = nat.peek().is_none() || x < il || y < it || x > il + dw || y > it + dh;
                            press.set(Some((pt.x, pt.y, out)));
                        }
                    }
                    let (bw, bh) = *boxsz.peek();
                    let s = zoom.peek().unwrap_or(fit);
                    let (px, py) = *pan.peek();
                    drag.set(Some((pt.x, pt.y, pan_clamp(px, nw * s, bw), pan_clamp(py, nh * s, bh))));
                }
            },
            onpointermove: move |e: PointerEvent| {
                let Some((x0, y0, px0, py0)) = *drag.peek() else { return };
                let pt = e.client_coordinates();
                let (bw, bh) = *boxsz.peek();
                let s = zoom.peek().unwrap_or(fit);
                pan.set((pan_clamp(px0 + pt.x - x0, nw * s, bw), pan_clamp(py0 + pt.y - y0, nh * s, bh)));
            },
            onpointerup: move |e: PointerEvent| {
                drag.set(None);
                // Over a chat: a click (not a drag) outside the picture closes it.
                if let Some((x0, y0, true)) = press.take() {
                    let pt = e.client_coordinates();
                    if (pt.x - x0).abs() < 4.0 && (pt.y - y0).abs() < 4.0 {
                        if let Some(h) = on_close {
                            h.call(());
                        }
                    }
                }
            },
            onpointercancel: move |_| { drag.set(None); press.set(None); },
            ondoubleclick: {
                let canvas = canvas.clone();
                move |e: MouseEvent| {
                    // Zoomed or panned: back to Fit ("double-click fits it to the pane").
                    if zoom.peek().is_some() {
                        fit_now();
                        return;
                    }
                    // To Actual size, the clicked point brought to the pane's middle.
                    let Some(c) = canvas() else { return };
                    let r = c.get_bounding_client_rect();
                    let pt = e.client_coordinates();
                    let (mx, my) = (pt.x - r.left() - r.width() / 2.0, pt.y - r.top() - r.height() / 2.0);
                    let (bw, bh) = *boxsz.peek();
                    let s = zoom.peek().unwrap_or(fit);
                    let (px, py) = *pan.peek();
                    let (px, py) = (pan_clamp(px, nw * s, bw), pan_clamp(py, nh * s, bh));
                    pan.set((pan_clamp(-(mx - px) / s, nw, bw), pan_clamp(-(my - py) / s, nh, bh)));
                    zoom.set(Some(1.0));
                }
            },
            onkeydown: move |e: KeyboardEvent| {
                let m = e.modifiers();
                if (m.ctrl() || m.meta()) && !m.alt() && !m.shift() {
                    if matches!(e.key(), Key::Character(ref c) if c.eq_ignore_ascii_case("c"))
                        && !super::image_copy::has_text_selection()
                    {
                        e.prevent_default();
                        e.stop_propagation();
                        super::image_copy::trigger_copy_image(url_key.clone(), copy_status);
                    }
                    return;
                }
                if m.ctrl() || m.meta() || m.alt() {
                    return;
                }
                let s = zoom.peek().unwrap_or(fit);
                let done = match e.key() {
                    Key::Character(c) if c == "+" || c == "=" => { zoom_to(s * 1.25, 0.0, 0.0); true }
                    Key::Character(c) if c == "-" || c == "−" || c == "_" => { zoom_to(s / 1.25, 0.0, 0.0); true }
                    Key::Character(c) if c == "0" => { fit_now(); true }
                    Key::Character(c) if c == "1" => { zoom_to(1.0, 0.0, 0.0); true }
                    Key::ArrowLeft => { if let Some(p) = prev_k.clone() { on_step.call(p); } true }
                    Key::ArrowRight => { if let Some(p) = next_k.clone() { on_step.call(p); } true }
                    Key::Escape if over => { if let Some(h) = on_close { h.call(()); } true }
                    _ => false,
                };
                if done {
                    e.prevent_default();
                    e.stop_propagation();
                }
            },
            oncontextmenu: move |e: MouseEvent| {
                if e.modifiers().shift() {
                    return;
                }
                e.prevent_default();
                e.stop_propagation();
                let pt = e.client_coordinates();
                super::image_copy::open_image_menu(
                    img_menu,
                    super::image_copy::ImageMenuReq {
                        x: pt.x,
                        y: pt.y,
                        url: url_menu.clone(),
                        status: copy_status,
                        open: None,
                    },
                );
            },
            img { class: "code-img block pointer-events-none", src: "{crate::link::auth_asset_url(&url)}", alt: "{rel}", draggable: "false", style: "{img_style}",
                onload: {
                    let mut loaded = loaded.clone();
                    move |_| loaded()
                },
            }
            if let Some(p) = prev_b {
                button { class: "img-prev left-3 {side}", title: "The {side_word} previous picture (←)",
                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                    ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                    onclick: move |_| on_step.call(p.clone()), "‹" }
            }
            if let Some(p) = next_b {
                button { class: "img-next right-3 {side}", title: "The {side_word} next picture (→)",
                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                    ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                    onclick: move |_| on_step.call(p.clone()), "›" }
            }
        }
        if !over {
        div { class: "code-status h-6 shrink-0 flex items-center gap-3 px-3 border-t border-raised text-faint text-[11px] whitespace-nowrap overflow-hidden",
            span { class: "truncate min-w-0", "{crate::safeshare::name(&rel, &rel, true)}" }
            if let Some(c) = count { span { class: "img-count tabular-nums text-fg-dim", "{c}" } }
            span { class: "ml-auto" }
            if let Some((w, h)) = nat() { span { class: "img-px tabular-nums", "{w} × {h}" } }
            if let Some(n) = bytes() { span { class: "img-bytes tabular-nums", "{size_words(n)}" } }
        }
        }
    }
}

/// Rendered Markdown page in Code with hover Copy Image button and right-click context menu
/// on inline `img.md-img` images (keeping raw Markdown HTML unchanged and `Shift+Right-Click` native).
#[component]
fn MdPageWithImageCopy(
    html: String,
    on_intent: EventHandler<ChatIntent>,
    open_from_page: EventHandler<String>,
) -> Element {
    let mut hovered_img = use_signal(|| None::<(String, f64, f64)>);
    let img_menu = try_use_context::<super::image_copy::ImageMenuCtx>();
    let copy_status = use_signal(super::image_copy::CopyStatus::default);
    let cur_copy = copy_status();
    rsx! {
        div {
            class: "code-page relative flex-1 min-h-0 overflow-auto",
            onmouseleave: move |_| hovered_img.set(None),
            onscroll: move |_| hovered_img.set(None),
            onmouseover: move |e: MouseEvent| {
                #[cfg(target_arch = "wasm32")]
                {
                    use dioxus::web::WebEventExt;
                    use wasm_bindgen::JsCast;
                    let ev = e.as_web_event();
                    let el = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                    if el.as_ref().and_then(|x| x.closest(".md-img-copy").ok().flatten()).is_some() {
                        return;
                    }
                    if let Some(img) = el.and_then(|x| x.closest("img.md-img").ok().flatten()) {
                        let src = img.get_attribute("src").unwrap_or_default();
                        if !src.is_empty() {
                            let r = img.get_bounding_client_rect();
                            hovered_img.set(Some((src, (r.right() - 8.0).max(8.0), (r.top() + 8.0).max(8.0))));
                            return;
                        }
                    }
                    hovered_img.set(None);
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let _ = (e, img_menu);
                }
            },
            oncontextmenu: move |e: MouseEvent| {
                if e.modifiers().shift() {
                    return;
                }
                #[cfg(target_arch = "wasm32")]
                {
                    use dioxus::web::WebEventExt;
                    use wasm_bindgen::JsCast;
                    let ev = e.as_web_event();
                    let el = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                    if let Some(img) = el.and_then(|x| x.closest("img.md-img").ok().flatten()) {
                        let src = img.get_attribute("src").unwrap_or_default();
                        if !src.is_empty() {
                            e.prevent_default();
                            e.stop_propagation();
                            let pt = e.client_coordinates();
                            super::image_copy::open_image_menu(
                                img_menu,
                                super::image_copy::ImageMenuReq {
                                    x: pt.x,
                                    y: pt.y,
                                    url: src,
                                    status: copy_status,
                                    open: None,
                                },
                            );
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let _ = (e, img_menu);
                }
            },
            onclick: move |e: MouseEvent| {
                use dioxus::web::WebEventExt;
                use wasm_bindgen::JsCast;
                let ev = e.as_web_event();
                if ev.ctrl_key() || ev.meta_key() || ev.shift_key() {
                    return;
                }
                let el = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                if let Some(w) = el.as_ref().and_then(|el| el.closest("a[href], a[data-ss-href]").ok().flatten()).filter(|a| !a.class_list().contains("file-link")) {
                    let href = crate::safeshare::real_href(&w);
                    if href.starts_with("http://") || href.starts_with("https://") {
                        e.prevent_default();
                        on_intent.call(ChatIntent::OpenInBrowser { url: href, folder: None, from: super::file_link::pane_at(&w) });
                    }
                    return;
                }
                let Some(a) = el.and_then(|el| el.closest("a.file-link").ok().flatten()) else { return };
                e.prevent_default();
                if ev.alt_key() {
                    on_intent.call(ChatIntent::OpenInEditor { path: a.get_attribute("data-abs").unwrap_or_default() });
                } else if let Some(r) = a.get_attribute("data-rel") {
                    open_from_page.call(r);
                }
            },
            div { class: "code-md md px-7 py-5 max-w-[920px]", dangerous_inner_html: "{html}" }
            if let Some((src, right_x, top_y)) = hovered_img() {
                {
                    let is_copied = cur_copy.is_copied();
                    let label = if is_copied { "Copied" } else if cur_copy.failed_reason().is_some() { "Copy failed" } else { "Copy image" };
                    let cls = if is_copied {
                        "border-green/60 bg-bg/95 text-green"
                    } else if cur_copy.failed_reason().is_some() {
                        "border-red/60 bg-bg/95 text-red"
                    } else {
                        "border-line2 bg-bg/90 text-fg hover:border-blue"
                    };
                    rsx! {
                        button {
                            r#type: "button",
                            class: "md-img-copy img-copy-btn fixed z-30 h-7 px-2 inline-flex items-center gap-1.5 rounded-[7px] border shadow-md text-[11.5px] cursor-pointer -translate-x-full {cls}",
                            "data-copied": if is_copied { "yes" } else { "no" },
                            style: "left: {right_x:.0}px; top: {top_y:.0}px;",
                            title: "{cur_copy.failed_reason().unwrap_or(\"Copy image to clipboard\")}",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                super::image_copy::trigger_copy_image(src.clone(), copy_status);
                            },
                            span { class: "flex", super::CopyIcon {} }
                            span { "{label}" }
                        }
                    }
                }
            }
        }
    }
}

/// Matches a search lists at most; past it the list says how many there are.
const FIND_SHOWN: usize = 2000;

/// A tree row's icon: a folder, its type's badge for a file, or a plain page for a file of no
/// known type.
#[component]
fn TreeIcon(name: String, is_dir: bool) -> Element {
    if is_dir {
        return rsx! { span { class: "tree-icon relative z-[1] shrink-0 text-blue flex", "data-icon": "folder", super::FolderIcon { size: 14 } } };
    }
    match crate::treelines::file_icon(&name) {
        Some(i) => rsx! {
            span { class: "tree-icon file-badge relative z-[1] shrink-0 {i.tone}", "data-icon": "{i.kind}", "{i.label}" }
        },
        None => rsx! {
            span { class: "tree-icon relative z-[1] shrink-0 text-faint flex", "data-icon": "file",
                svg { width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.3", stroke_linejoin: "round", "aria-hidden": "true",
                    path { d: "M4 2.5h5l3 3v8H4Z" }
                    path { d: "M9 2.5v3h3" }
                }
            }
        },
    }
}

/// One level of the tree, by its path in the tree.
async fn load_level(call: &GitCall, roots: &[(String, String)], dir: &str, show_hidden: bool) -> Result<Vec<wire::PathEntry>, String> {
    let (folder, rel) = split_root(roots, dir);
    ask::<Vec<wire::PathEntry>>(call, GitRequest::Level { folder, dir: rel, show_hidden }).await
}

/// A loaded folder's rows, and each open folder's under it (a folder open but not loaded yet shows
/// nothing until its level comes).
/// One row of the Code tree: (depth, name, path in the tree, is a folder, git ignores it).
type Row = (usize, String, String, bool, bool);

fn level_rows(lv: &HashMap<String, Vec<wire::PathEntry>>, ex: &BTreeSet<String>, dir: &str, depth: usize, out: &mut Vec<Row>) {
    let Some(entries) = lv.get(dir) else { return };
    for e in entries {
        let path = if dir.is_empty() { e.name.clone() } else { format!("{dir}/{}", e.name) };
        out.push((depth, e.name.clone(), path.clone(), e.dir, e.ignored));
        if e.dir && ex.contains(&path) {
            level_rows(lv, ex, &path, depth + 1, out);
        }
    }
}

/// A project's folders as the roots of one tree: (its name in the tree, its path). A name
/// taken by an earlier folder gets " 2", " 3", …
pub fn root_keys(folders: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for f in folders {
        let base = folder_name(f).replace('/', "_");
        let mut key = base.clone();
        let mut n = 2;
        while out.iter().any(|(k, _)| *k == key) {
            key = format!("{base} {n}");
            n += 1;
        }
        out.push((key, f.clone()));
    }
    out
}

/// A tree path's folder and its path in that folder.
pub fn split_root(roots: &[(String, String)], p: &str) -> (String, String) {
    match roots {
        [(k, abs)] if k.is_empty() => (abs.clone(), p.to_owned()),
        _ => {
            let (key, rel) = p.split_once('/').unwrap_or((p, ""));
            let abs = roots.iter().find(|(k, _)| k == key).map(|(_, a)| a.clone()).unwrap_or_default();
            (abs, rel.to_owned())
        }
    }
}

#[cfg(test)]
mod root_tests {
    use super::*;

    #[test]
    fn a_picture_zooms_about_the_mouse_and_never_pans_past_its_edges() {
        // The picture's point under the mouse stays there: 100 px right of the middle, at 1× with
        // no pan, is the picture's point 100; at 2× it must still be under the mouse.
        let p2 = zoom_about(0.0, 100.0, 1.0, 2.0);
        assert!(((100.0 - p2) / 2.0 - 100.0).abs() < 1e-9);
        assert_eq!(p2, -100.0);
        // Smaller than the pane: centred; larger: stops where its edge meets the pane's.
        assert_eq!(pan_clamp(250.0, 800.0, 900.0), 0.0);
        assert_eq!(pan_clamp(500.0, 1600.0, 900.0), 350.0);
        assert_eq!(pan_clamp(-500.0, 1600.0, 900.0), -350.0);
        assert_eq!(pan_clamp(120.0, 1600.0, 900.0), 120.0);
    }

    #[test]
    fn each_kind_of_file_has_its_view() {
        assert_eq!(view_of("README.md"), View::Markdown);
        assert_eq!(view_of("docs/b2-room.JPG"), View::Image);
        assert_eq!(view_of("a.webp"), View::Image);
        assert_eq!(view_of("logo.svg"), View::Svg);
        assert_eq!(view_of("greet.py"), View::Text);
        assert_eq!(view_of("board.pdf"), View::Text, "PDFs are the Browser pane's (item 5)");
        assert_eq!(view_of("vid/clip.MP4"), View::Video);
        assert_eq!(view_of("a.webm"), View::Video);
        assert_eq!(view_of("b.mkv"), View::Video);
        assert_eq!(view_of("takes/a.MP3"), View::Video);
        assert_eq!(view_of("b.wav"), View::Video);
        assert_eq!(size_words(188 * 1024 + 100), "188 KB");
        assert_eq!(size_words(512), "512 B");
        assert_eq!(size_words(3 * 1_048_576 / 2), "1.5 MB");
        assert_eq!(tree_key(&[(String::new(), "/w".into())], "docs/a.md"), "");
        assert_eq!(tree_key(&[("a".into(), "/a".into()), ("b".into(), "/b".into())], "b/docs/a.md"), "b");
    }

    #[test]
    fn a_projects_folders_are_roots_by_name() {
        let r = root_keys(&["/a/harness".into(), "/b/try-here".into(), "/c/try-here".into()]);
        assert_eq!(r.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["harness", "try-here", "try-here 2"]);
        assert_eq!(split_root(&r, "try-here 2/src/a.py"), ("/c/try-here".into(), "src/a.py".into()));
        let one = vec![(String::new(), "/w".to_owned())];
        assert_eq!(split_root(&one, "src/a.py"), ("/w".into(), "src/a.py".into()));
    }
}

/// The history as the lane graph: commits are nodes, merges hollow. Colours: blue for
/// HEAD's first-parent line, then violet, teal, pink and ice in the order branches first appear,
/// kept along each first-parent chain.
pub fn git_graph(commits: &[wire::GitCommit], head: Option<&str>) -> (Vec<crate::lanegraph::GraphRow>, usize) {
    use std::collections::{HashMap, HashSet};
    let by: HashMap<&str, &wire::GitCommit> = commits.iter().map(|c| (c.sha.as_str(), c)).collect();
    let mut head_line = HashSet::new();
    let mut at = head.map(str::to_owned);
    while let Some(h) = at {
        if !head_line.insert(h.clone()) {
            break;
        }
        at = by.get(h.as_str()).and_then(|c| c.parents.first().cloned());
    }
    let mut colour: HashMap<String, String> = HashMap::new();
    let mut next = 0usize;
    for c in commits {
        let col = match colour.get(&c.sha) {
            Some(x) => x.clone(),
            None if head_line.contains(&c.sha) => "#7aa2f7".to_owned(),
            None => {
                let x = super::branches::SUB_COLOURS[next % 4].to_owned();
                next += 1;
                x
            }
        };
        colour.insert(c.sha.clone(), col.clone());
        if let Some(p) = c.parents.first() {
            colour.entry(p.clone()).or_insert_with(|| if head_line.contains(p) { "#7aa2f7".to_owned() } else { col.clone() });
        }
    }
    let nodes: Vec<crate::lanegraph::GraphNode> = commits
        .iter()
        .map(|c| crate::lanegraph::GraphNode {
            id: c.sha.clone(),
            colour: colour.get(&c.sha).cloned().unwrap_or_else(|| "#7aa2f7".into()),
            parents: c.parents.clone(),
            dot: if c.parents.len() > 1 { Dot::Hollow } else { Dot::Filled },
        })
        .collect();
    let rows = crate::lanegraph::layout(&nodes);
    let lanes = rows.iter().map(|r| r.width).max().unwrap_or(1);
    (rows, lanes)
}

/// Folded runs: (first index, length) of commits after the first 3 of a run of more than 8 alone on
/// one lane, with no ref and no merge.
pub fn git_folds(commits: &[wire::GitCommit], rows: &[crate::lanegraph::GraphRow], head: Option<&str>) -> Vec<(usize, usize)> {
    let alone = |i: usize| {
        let (c, r) = (&commits[i], &rows[i]);
        r.width == 1 && r.through.is_empty() && c.refs.is_empty() && c.parents.len() <= 1 && Some(c.sha.as_str()) != head
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < commits.len() {
        if !alone(i) {
            i += 1;
            continue;
        }
        let start = i;
        while i < commits.len() && alone(i) {
            i += 1;
        }
        let len = i - start;
        if len > 8 {
            out.push((start + 3, len - 3));
        }
    }
    out
}
