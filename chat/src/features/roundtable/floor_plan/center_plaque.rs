//! Read-only center plaque for the Round Table: displays how programs run without triggering
//! any `/run` subprocess or form submission.

use dioxus::prelude::*;
use feat_roundtable::doc::RunRow;

#[component]
pub fn CenterPlaque(run: Option<RunRow>) -> Element {
    match run {
        Some(r) => {
            let shown = r
                .address
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .to_owned();
            rsx! {
                div { class: "rt-plaque", title: "Read-only runtime summary",
                    div { "{r.label}" }
                    div { class: "rt-plaque-where", "{shown} (read-only)" }
                }
            }
        }
        None => rsx! {
            div { class: "rt-plaque",
                div { "run: not known" }
                div { class: "rt-plaque-where", "how this repo runs is not known" }
            }
        },
    }
}
