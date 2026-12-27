//! History viewpoint: commit list, detail inspector, open-made-maps, and opt-in make-the-maps.

use dioxus::prelude::*;
use feat_roundtable::nav_types::{Commit, DeskFilter, Viewpoint, kept_commits};

use crate::features::roundtable::{
    api,
    state::{Feed, PaneConfig, Places, Tabs, go},
};

fn short_date(iso: &str) -> String {
    match (iso.get(..10), iso.get(11..16)) {
        (Some(d), Some(t)) => format!("{d} {t}"),
        _ => iso.to_string(),
    }
}

fn changes(c: &Commit) -> String {
    let n = c.files.len();
    let files = if n == 1 {
        "1 file".to_string()
    } else {
        format!("{n} files")
    };
    let all = |w: &str| !c.files.is_empty() && c.files.iter().all(|f| f.change == w);
    let how = if all("added") {
        "added"
    } else if all("deleted") {
        "deleted"
    } else {
        "changed"
    };
    format!("{files} {how}")
}

#[component]
pub fn HistoryView(project: String, repo: String, desk: Option<DeskFilter>) -> Element {
    let feed = use_context::<Feed>();
    let tabs = use_context::<Tabs>();
    let places = use_context::<Places>();
    let cfg = use_context::<PaneConfig>();
    let allow_writes = cfg.0.read().allow_writes;
    let mut chosen = use_signal(|| None::<String>);
    let mut errors = use_signal(std::collections::HashMap::<String, String>::new);

    let list = feed
        .commits
        .read()
        .get(&(project.clone(), repo.clone()))
        .cloned();
    let Some(list) = list else {
        return rsx! { p { class: "mdb-empty mdb-view-note", "Loading commit history..." } };
    };
    if list.is_empty() {
        return rsx! { p { class: "mdb-empty mdb-view-note", "No commits stored for this repository yet." } };
    }
    let list = kept_commits(&list, desk.as_ref());
    if list.is_empty() {
        return rsx! { p { class: "mdb-empty mdb-view-note", "No stored commit changed this desk's folder." } };
    }
    let sel = chosen
        .read()
        .clone()
        .and_then(|s| list.iter().find(|c| c.sha == s).cloned())
        .unwrap_or_else(|| list[0].clone());

    let make = {
        let (project, repo) = (project.clone(), repo.clone());
        move |sha: String| {
            let (project, repo) = (project.clone(), repo.clone());
            spawn(async move {
                match api::trigger_commit_maps(&project, &repo, &sha).await {
                    Ok(_) => {
                        errors.with_mut(|m| m.remove(&sha));
                    }
                    Err(e) => {
                        errors.with_mut(|m| {
                            m.insert(sha, e.display_line());
                        });
                    }
                }
            });
        }
    };

    let open = {
        let (project, places) = (project.clone(), places.clone());
        move |sha: String| {
            let slug = project.clone();
            go(tabs, &places, |open, _| {
                if let Some(t) = open.iter_mut().find(|t| t.slug == slug) {
                    t.commit = Some(sha);
                    t.viewpoint = Viewpoint::SystemView;
                }
            });
        }
    };

    let card = |c: Commit| {
        let running = c.job.as_ref().is_some_and(|j| j.state == "running");
        let is_made = !c.maps.is_empty();
        let on = c.sha == sel.sha;
        let err = errors
            .read()
            .get(&c.sha)
            .cloned()
            .or_else(|| c.job.as_ref().and_then(|j| j.error.clone()));
        let step = c
            .job
            .as_ref()
            .filter(|j| j.state == "running")
            .map(|j| j.step.clone());
        let (make, open) = (make.clone(), open.clone());
        let sha = c.sha.clone();
        let disabled = running || (!is_made && !allow_writes);
        rsx! {
            div {
                key: "{c.sha}",
                class: if on { "mdb-commit mdb-commit-on" } else { "mdb-commit" },
                onclick: move |_| chosen.set(Some(sha.clone())),
                div { class: "mdb-commit-side",
                    code { class: "mdb-proj-sha", title: "{c.sha}", "{c.short}" }
                    span { class: "mdb-proj-muted mdb-commit-state",
                        if running { "making..." } else if is_made { "maps made" } else { "not made" }
                    }
                    button {
                        class: "mdb-btn mdb-btn-small",
                        disabled,
                        title: if is_made {
                            "open the System view at this commit"
                        } else if !allow_writes {
                            "Enable 'Allow map rebuilds and flush' in Settings -> Advanced -> Prototypes -> 2D Map Debugger & Round Table"
                        } else {
                            "make the three maps at this commit"
                        },
                        onclick: {
                            let sha = c.sha.clone();
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                if is_made { open(sha.clone()) } else { make(sha.clone()) }
                            }
                        },
                        if running {
                            "making..."
                        } else if is_made {
                            "open the maps"
                        } else {
                            "make the maps"
                        }
                    }
                }
                div { class: "mdb-commit-main",
                    div { class: "mdb-commit-subject", "{c.subject}" }
                    div { class: "mdb-proj-muted", "{c.author} · {short_date(&c.date)} · {changes(&c)}" }
                    if let Some(s) = step { div { class: "mdb-commit-step", "{s}" } }
                    if let Some(e) = err { div { class: "mdb-proj-bad", "{e}" } }
                    ul { class: "mdb-proj-files",
                        for f in c.files.iter() {
                            li { key: "{f.path}",
                                span { class: "mdb-proj-change mdb-proj-change-{f.change}", title: "{f.change}",
                                    match f.change.as_str() { "added" => "A", "deleted" => "D", _ => "M" }
                                }
                                " {f.path}"
                            }
                        }
                    }
                }
            }
        }
    };

    let sel_made = !sel.maps.is_empty();
    let sel_running = sel.job.as_ref().is_some_and(|j| j.state == "running");
    let sel_disabled = sel_running || (!sel_made && !allow_writes);

    rsx! {
        div { class: "mdb-history",
            div { class: "mdb-history-list",
                if let Some(d) = desk.as_ref() {
                    p { class: "mdb-history-desk",
                        if list.len() == 1 { "The commit that changed " } else { "The {list.len()} commits that changed " }
                        b { "{d.name}" }
                        "'s folder."
                    }
                }
                for c in list.clone() { {card(c)} }
                p { class: "mdb-proj-muted mdb-history-foot",
                    "\"make the maps\" builds historical maps for a commit (enable rebuilds in Settings if disabled)."
                }
            }
            aside { class: "mdb-history-detail",
                h2 { class: "mdb-history-sha", "{sel.short}" }
                div { class: "mdb-proj-muted", "{sel.author} · {short_date(&sel.date)}" }
                pre { class: "mdb-history-message", "{sel.message}" }
                button {
                    class: "mdb-btn",
                    disabled: sel_disabled,
                    onclick: {
                        let sha = sel.sha.clone();
                        let (make, open) = (make.clone(), open.clone());
                        move |_| if sel_made { open(sha.clone()) } else { make(sha.clone()) }
                    },
                    if sel_running {
                        "making the maps..."
                    } else if sel_made {
                        "open its maps"
                    } else {
                        "make its maps"
                    }
                }
            }
        }
    }
}
