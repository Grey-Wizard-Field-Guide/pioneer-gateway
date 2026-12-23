//! Dragging a pane edge (flag `pane-drag-standard`;, on production: "something is really wrong with
//! dragging pane edges … it pops if I move the 3rd party/core shared edge"; "I just want this edge dragging to work as
//! expected following standard practice"). The one seam between the drag as it was and the drag as tiling editors
//! do it: the edge follows the pointer 1:1, stops where a pane meets its least size (380 × 240), moves only its
//! own two sides, and the layout is saved once, when the drag ends.
//!
//! What popped: a split was named by its first pane and its direction alone. A split nested at the start of
//! another's first part, in the same direction, has the same name (the owner's core | 3rd party split sits at the
//! start of the outer row's first part), so dragging its edge found the outer split instead: the outer edge moved
//! to where the pointer was over the inner split, and the edge under the pointer jumped away from it.
//!
//! The flag is read once, when a drag starts: the drag carries the split's second name ([`Resize::second`]) only
//! with it on, and every step of that drag asks that, not the flag.

use crate::workspace as wsp;
use wire::{SplitDir, WorkspaceTab};

/// Standard tiling-editor pane edge dragging is always enabled.
pub fn standard() -> bool {
    true
}

/// [`standard`], read where the reader (an effect) must not run again when the registry changes.
pub fn standard_untracked() -> bool {
    true
}

/// A divider's drag as it starts: the split it moves, named by its first part's first pane (`first`) and, with the
/// flag on (`on`), its second part's first pane (`second`), and the ratios it may move between on a split `len` px
/// long. Off: the split named by `first` alone and its bounds as before.
pub fn begin(on: bool, tab: &WorkspaceTab, first: &str, second: &str, dir: SplitDir, len: f64) -> (Option<String>, f32, f32) {
    if on {
        let (lo, hi) = wsp::drag_bounds(tab, first, second, dir, len).unwrap_or((0.1, 0.9));
        (Some(second.to_owned()), lo, hi)
    } else {
        let (lo, hi) = wsp::ratio_bounds(tab, first, dir, len).unwrap_or((0.1, 0.9));
        (None, lo, hi)
    }
}

/// One move of a divider's drag: the split it started on takes `ratio` (already kept inside the drag's bounds).
pub fn set(tab: &mut WorkspaceTab, first: &str, second: Option<&str>, dir: SplitDir, ratio: f32) {
    match second {
        Some(second) => wsp::set_ratio_at(tab, first, second, dir, ratio),
        None => wsp::set_ratio(tab, first, dir, ratio),
    }
}

/// Whether the layout's save to the Gateway waits: with the flag on (`on`), while an edge or a float is being
/// dragged (`dragging`), so the layout is saved once, when the drag ends. Off: never (saved on every move).
pub fn hold_save(on: bool, dragging: bool) -> bool {
    on && dragging
}

/// A divider's key on the page: with the flag on, both its parts' first panes, so two dividers never share one
/// (off, a split nested at the start of another in the same direction had its outer split's key, as before).
pub fn divider_key(on: bool, first: &str, second: &str, row: bool) -> String {
    if on {
        format!("{first}-{second}-{row}")
    } else {
        format!("{first}-{row}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_holds_nothing_and_keys_as_before() {
        assert!(!hold_save(false, true));
        assert!(hold_save(true, true));
        assert!(!hold_save(true, false));
        assert_eq!(divider_key(false, "a", "b", true), "a-true");
        assert_eq!(divider_key(true, "a", "b", true), "a-b-true");
    }
}
