//! Bottom store summary bar showing live counts for the open project.

use dioxus::prelude::*;

use crate::features::roundtable::state::Feed;

#[component]
pub fn StoreLine(project: String) -> Element {
    let feed = use_context::<Feed>();
    let p = feed.open.read().get(&project).cloned();
    let Some(p) = p else {
        return rsx! {
            footer { class: "mdb-storeline",
                span { class: "mdb-proj-muted", "store · loading..." }
            }
        };
    };
    let s = p.store.clone().unwrap_or_default();
    let count = |n: u64, one: &str| {
        if n == 1 {
            format!("{n} {one}")
        } else {
            format!("{n} {one}s")
        }
    };
    let right = format!(
        "{} · {}",
        count(p.folders.len() as u64, "folder"),
        count(p.repos.len() as u64, "repo")
    );
    rsx! {
        footer { class: "mdb-storeline",
            span { class: if s.breaks > 0 { "mdb-dot mdb-dot-waiting" } else { "mdb-dot mdb-dot-ok" } }
            span { class: "mdb-storeline-counts",
                "store · {count(s.nodes, \"node\")} · {count(s.edges, \"link\")} · {count(s.assets, \"asset\")} · {s.embedded} embedded · buffer {s.buffer} · "
                span { class: if s.breaks > 0 { "mdb-proj-bad" } else { "" }, {count(s.breaks, "rule break")} }
            }
            span { class: "mdb-storeline-right mdb-proj-muted", "{right}" }
        }
    }
}
