//! A dialog drawn from inside a pane, put in the browser's top layer (pioneer-ux-codex-testing's T11).
//!
//! A pane's dialogs (the branch menu's New worktree…, Switch and Busy, a copy's Merge… and Remove…, the mailbox)
//! are drawn in the pane's own part of the page, so their `z-40` counts only inside whatever stacking context
//! the pane sits in (a pane slot is one of its own, at `z-index: 0`, whenever the tab holds a float: `PaneArea`);
//! with several panes, panes drawn after it covered the dialog and took its clicks. In the top layer
//! the dialog is above every pane, float and page part, whatever their stacking. A manual popover: nothing else
//! changes (no focus moved, no Esc of its own, the page not made inert); the dialog keeps its place in the
//! page's tree, so its events and contexts are its pane's as before.

use dioxus::prelude::*;
use wasm_bindgen::JsCast;

/// The dialog's backdrop and box, as before, inside one full-window layer in the top layer. The layer itself
/// takes no clicks (`.top-layer` in tailwind.input.css): only what is drawn in it does.
#[component]
pub fn TopLayer(children: Element) -> Element {
    rsx! {
        div { class: "top-layer", "popover": "manual",
            onmounted: move |e: MountedEvent| {
                if let Some(el) = e.data().downcast::<web_sys::Element>() {
                    show(el);
                }
            },
            {children}
        }
    }
}

/// `showPopover()`, where the browser has it (one without it draws the layer where it is, as before).
fn show(el: &web_sys::Element) {
    let Ok(f) = js_sys::Reflect::get(el, &"showPopover".into()) else { return };
    if let Ok(f) = f.dyn_into::<js_sys::Function>() {
        // Throws only when already shown.
        let _ = f.call0(el);
    }
}
