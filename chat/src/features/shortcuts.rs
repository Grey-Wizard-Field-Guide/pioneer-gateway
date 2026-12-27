//! Central prototype keyboard shortcut registry and actionable-pane resolution.
//!
//! Every prototype feature that registers a keyboard shortcut must declare it in
//! [`PROTOTYPE_SHORTCUTS`] so the duplicate-chord unit test catches collisions against core
//! [`crate::components::settings::SHORTCUTS`] and across sibling prototypes at test time.

use std::collections::BTreeMap;

use crate::workspace;

/// One prototype-owned keyboard shortcut entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrototypeShortcut {
    pub flag: &'static str,
    pub chord: &'static str,
    pub summary: &'static str,
    pub click_alternative: &'static str,
}

/// Central table of prototype keyboard shortcuts (one entry per line).
pub const PROTOTYPE_SHORTCUTS: &[PrototypeShortcut] = &[];

/// Normalize a chord label (or slash-separated group like `"Alt [ / Alt ]"`) into canonical
/// lowercase individual chord keys for collision detection.
fn split_chords(raw: &str) -> Vec<String> {
    raw.split(" / ")
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Return any duplicate chord collisions across `core` shortcuts and `prototypes` as
/// `(canonical_chord, first_owner, colliding_owner)`.
pub fn find_duplicate_chords(
    core: &[(&str, &str, &str)],
    prototypes: &[PrototypeShortcut],
) -> Vec<(String, String, String)> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut dupes = Vec::new();
    for &(raw, summary, _) in core {
        let owner = format!("core:{summary}");
        for chord in split_chords(raw) {
            if let Some(prev) = seen.get(&chord) {
                dupes.push((chord, prev.clone(), owner.clone()));
            } else {
                seen.insert(chord, owner.clone());
            }
        }
    }
    for p in prototypes {
        let owner = format!("prototype:{}:{}", p.flag, p.summary);
        for chord in split_chords(p.chord) {
            if let Some(prev) = seen.get(&chord) {
                dupes.push((chord, prev.clone(), owner.clone()));
            } else {
                seen.insert(chord, owner.clone());
            }
        }
    }
    dupes
}

/// Resolve the single actionable pane for the active workspace tab once, handling both Overview
/// (multi-pane desktop) and Focus (squeezed single-pane) layouts uniformly.
pub fn resolve_actionable_pane(ws: &wire::Workspace, area: (f64, f64)) -> Option<String> {
    let tab = crate::components::shown_active(
        ws,
        crate::safeshare::project_absent_now,
    )
    .map(|i| &ws.tabs[i])?;
    if !tab.focused.is_empty() && workspace::find(tab, &tab.focused).is_some() {
        return Some(tab.focused.clone());
    }
    if workspace::squeezed(&tab.layout, area) {
        return workspace::panes(tab).into_iter().next().map(|(id, _)| id);
    }
    workspace::panes(tab).into_iter().next().map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::settings::SHORTCUTS;

    #[test]
    fn no_duplicate_chords_between_core_and_prototype_shortcuts() {
        let dupes = find_duplicate_chords(SHORTCUTS, PROTOTYPE_SHORTCUTS);
        assert!(dupes.is_empty(), "duplicate shortcut chords detected: {dupes:?}");
    }

    #[test]
    fn duplicate_chord_detector_catches_core_and_peer_collisions() {
        let colliding = [
            PrototypeShortcut {
                flag: "proto-one",
                chord: "ctrl k",
                summary: "Collides with core Open box",
                click_alternative: "toolbar button",
            },
            PrototypeShortcut {
                flag: "proto-two",
                chord: "Alt X",
                summary: "First Alt X action",
                click_alternative: "pane button",
            },
            PrototypeShortcut {
                flag: "proto-three",
                chord: "Alt  x",
                summary: "Second Alt X action",
                click_alternative: "menu item",
            },
        ];
        let dupes = find_duplicate_chords(SHORTCUTS, &colliding);
        assert_eq!(dupes.len(), 2, "{dupes:?}");
        assert!(dupes.iter().any(|(c, _, _)| c == "ctrl k"));
        assert!(dupes.iter().any(|(c, _, _)| c == "alt x"));
    }

    #[test]
    fn resolve_actionable_pane_handles_overview_and_squeezed_focus() {
        let mut ws = wire::Workspace {
            active: "t1".into(),
            safe_share: false,
            tabs: vec![wire::WorkspaceTab {
                id: "t1".into(),
                project: None,
                focused: "p2".into(),
                layout: wire::Layout::Split {
                    dir: wire::SplitDir::Row,
                    ratio: 0.5,
                    a: Box::new(wire::Layout::Pane {
                        id: "p1".into(),
                        session: Some("s1".into()),
                        widget: None,
                        locked: false,
                    }),
                    b: Box::new(wire::Layout::Pane {
                        id: "p2".into(),
                        session: Some("s2".into()),
                        widget: None,
                        locked: false,
                    }),
                },
                floats: vec![],
            }],
            projects: vec![],
        };
        // Wide Overview viewport: focused pane wins.
        assert_eq!(resolve_actionable_pane(&ws, (1440.0, 900.0)).as_deref(), Some("p2"));
        // Squeezed Focus viewport: focused pane still resolves deterministically.
        assert_eq!(resolve_actionable_pane(&ws, (480.0, 700.0)).as_deref(), Some("p2"));
        // Missing/stale focus falls back cleanly to the first layout pane.
        ws.tabs[0].focused = "gone".into();
        assert_eq!(resolve_actionable_pane(&ws, (1440.0, 900.0)).as_deref(), Some("p1"));
        assert_eq!(resolve_actionable_pane(&ws, (480.0, 700.0)).as_deref(), Some("p1"));
    }
}
