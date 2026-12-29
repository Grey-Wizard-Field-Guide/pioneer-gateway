//! Frontend UI seam guardrails for isolated prototype features.
//!
//! Prototypes register their shortcuts in [`shortcuts::PROTOTYPE_SHORTCUTS`], scope any prototype
//! CSS strictly under `[data-proto-<flag>]` ([`proto_scope_attr`]), and never read sibling
//! prototype flags directly.

pub mod api;
pub mod display_host;
pub mod hub;
pub mod input_bus;
pub mod keymap;
pub mod roll;
pub mod shortcuts;
mod roundtable;
mod zoom_view;

/// Central registration point for interactive workspace display prototypes.
pub fn registered_display_adapters() -> Vec<std::rc::Rc<dyn display_host::DisplayModeAdapter>> {
    vec![zoom_view::adapter()]
}

/// Central registration point for workspace-pane prototypes mounted via `FeaturePaneDef`.
pub fn registered_feature_panes() -> &'static [&'static display_host::FeaturePaneDef] {
    &[
        &roundtable::ROUND_TABLE_PANE,
        &roll::AGENT_ROSTER_PANE,
        &hub::PIONEER_HUB_PANE,
    ]
}

fn page_privacy_hidden(chat: Option<&str>, folder: &str) -> bool {
    if folder.is_empty() {
        crate::safeshare::absent(chat, &[])
    } else {
        crate::safeshare::absent(chat, &[folder])
    }
}

fn page_privacy_mask_name(full: &str, shown: &str) -> String {
    crate::safeshare::name(full, shown, false)
}

fn page_privacy_mask_text(text: &str) -> String {
    crate::safeshare::m(text)
}

/// Shared page-side privacy hooks backed by `crate::safeshare` for isolated feature views.
pub fn privacy_hooks() -> feature_slots::FeaturePrivacyHooks {
    feature_slots::FeaturePrivacyHooks {
        hidden: page_privacy_hidden,
        mask_name: page_privacy_mask_name,
        mask_text: page_privacy_mask_text,
    }
}

/// Return the Flag-OFF helper note for a registered feature-pane prototype, if any.
pub fn feature_pane_off_note(flag: &str) -> Option<&'static str> {
    registered_feature_panes()
        .iter()
        .find(|p| p.flag == flag)
        .map(|p| p.flag_off_note)
}

/// Canonical DOM attribute name scoping a prototype's styles (`[data-proto-<flag>]`).
pub fn proto_scope_attr(flag: &str) -> String {
    format!("data-proto-{flag}")
}

/// Prototype labels that conflict with `target` in `catalog` (symmetric).
pub fn conflicting_labels(catalog: &[wire::PrototypeInfo], target: &str) -> Vec<String> {
    let mut out = Vec::new();
    let target_entry = catalog.iter().find(|p| p.name == target);
    for entry in catalog {
        if entry.name == target {
            continue;
        }
        let direct = target_entry.is_some_and(|t| t.conflicts_with.iter().any(|c| c == &entry.name));
        let reverse = entry.conflicts_with.iter().any(|c| c == target);
        if (direct || reverse) && !out.contains(&entry.label) {
            out.push(entry.label.clone());
        }
    }
    out
}

/// Prototype flag names that conflict with `target` in `catalog` (symmetric).
pub fn conflicting_flags(catalog: &[wire::PrototypeInfo], target: &str) -> Vec<String> {
    let mut out = Vec::new();
    let target_entry = catalog.iter().find(|p| p.name == target);
    for entry in catalog {
        if entry.name == target {
            continue;
        }
        let direct = target_entry.is_some_and(|t| t.conflicts_with.iter().any(|c| c == &entry.name));
        let reverse = entry.conflicts_with.iter().any(|c| c == target);
        if (direct || reverse) && !out.contains(&entry.name) {
            out.push(entry.name.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_helpers_are_symmetric() {
        let catalog = vec![
            wire::PrototypeInfo {
                name: "proto-a".into(),
                label: "Alpha".into(),
                summary: "A".into(),
                owner_story: "test".into(),
                surface: vec![wire::UiSurface::TopBar],
                conflicts_with: vec!["proto-b".into()],
            },
            wire::PrototypeInfo {
                name: "proto-b".into(),
                label: "Beta".into(),
                summary: "B".into(),
                owner_story: "test".into(),
                surface: vec![wire::UiSurface::TopBar],
                conflicts_with: vec![],
            },
        ];
        assert_eq!(conflicting_flags(&catalog, "proto-a"), vec!["proto-b"]);
        assert_eq!(conflicting_flags(&catalog, "proto-b"), vec!["proto-a"]);
        assert_eq!(conflicting_labels(&catalog, "proto-b"), vec!["Alpha"]);
        assert_eq!(proto_scope_attr("proto-a"), "data-proto-proto-a");
    }
}
