//! The agent's icon, the same in every view: the path data its entry declares, on its own colour
//! (`crate::agents::icon`). Plus the folder and branch glyphs.

use dioxus::prelude::*;
use wire::AgentKind;

#[component]
pub fn AgentIcon(kind: AgentKind, #[props(default = 16)] size: u32) -> Element {
    // Drawn from its entry (`crate::agents::icon`).
    crate::agents::icon(kind, size.to_string())
}

#[component]
pub fn FolderIcon(#[props(default = 14)] size: u32) -> Element {
    let s = size.to_string();
    rsx! {
        svg { class: "shrink-0", width: "{s}", height: "{s}", view_box: "0 0 16 16", "aria-hidden": "true",
            path { d: "M1.8 4.2c0-.7.5-1.2 1.2-1.2h3.1l1.5 1.6h5.4c.7 0 1.2.5 1.2 1.2v6.1c0 .7-.5 1.2-1.2 1.2H3c-.7 0-1.2-.5-1.2-1.2Z",
                fill: "none", stroke: "currentColor", stroke_width: "1.3", stroke_linejoin: "round" }
        }
    }
}

#[component]
pub fn BranchIcon(#[props(default = 13)] size: u32) -> Element {
    let s = size.to_string();
    rsx! {
        svg { class: "shrink-0", width: "{s}", height: "{s}", view_box: "0 0 16 16", "aria-hidden": "true",
            g { fill: "none", stroke: "currentColor", stroke_width: "1.3",
                circle { cx: "5", cy: "3.6", r: "1.5" }
                circle { cx: "5", cy: "12.4", r: "1.5" }
                circle { cx: "11", cy: "5.6", r: "1.5" }
                path { d: "M5 5.1v5.8M11 7.1c0 2.3-2.2 2.9-5.6 3.6" }
            }
        }
    }
}

/// A copy of a repository (a git worktree): two sheets, one over the other.
#[component]
pub fn CopyIcon(#[props(default = 14)] size: u32) -> Element {
    let s = size.to_string();
    rsx! {
        svg { class: "shrink-0", width: "{s}", height: "{s}", view_box: "0 0 16 16", "aria-hidden": "true",
            g { fill: "none", stroke: "currentColor", stroke_width: "1.3",
                rect { x: "2", y: "3", width: "8", height: "7", rx: "1.2" }
                rect { x: "6", y: "6", width: "8", height: "7", rx: "1.2" }
            }
        }
    }
}
