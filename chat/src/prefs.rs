//! The app-wide settings as the page reads them, and a folder's own values over them.
//! Provided by the page as [`PrefsCtx`]; the cards read their folding from it, and the root its
//! sizes. Pure functions here, so the rule "a folder's own value wins" is unit tested.

use dioxus::prelude::*;
use wire::{FolderSettings, Folders, Folding, SettingsState, WhenDone};

/// What the page provides: the host's settings and facts, and every folder's settings.
#[derive(Clone, Copy)]
pub struct PrefsCtx {
    pub state: ReadSignal<SettingsState>,
    pub folders: ReadSignal<Folders>,
}

impl PrefsCtx {
    /// The folding in `folder`: the app-wide values, with the folder's own over them. Subscribes.
    pub fn folding(&self, folder: &str) -> Folding {
        folding_for(&self.state.read().settings.folding, &self.folders.read().folders, folder)
    }
}

/// App-wide folding, with a folder's own values over it.
/// The nearest folder wins: each value from the folder itself, else from the nearest
/// folder it is inside that sets one, else app-wide.
pub fn folding_for(app: &Folding, folders: &[FolderSettings], folder: &str) -> Folding {
    let mut f = app.clone();
    if let Some((v, _)) = wire::nearest_setting(folders, folder, |s| s.fold_subagents) {
        f.subagents = v;
    }
    if let Some((v, _)) = wire::nearest_setting(folders, folder, |s| s.fold_tools) {
        f.tools = v;
    }
    f
}

/// The folding where a card is drawn (today's, outside a page that provides settings).
pub fn folding_here(folder: &str) -> Folding {
    try_consume_context::<PrefsCtx>().map(|p| p.folding(folder)).unwrap_or_default()
}

/// The page's zoom from the interface size (1 at the usual 13 px), read where a component renders.
pub fn ui_zoom() -> f64 {
    try_consume_context::<PrefsCtx>()
        .map(|p| (p.state.read().settings.appearance.ui_px / wire::Appearance::UI).clamp(0.5, 2.0) as f64)
        .unwrap_or(1.0)
}

/// Panel Top Session Title: a chat pane's name on its own line at the top of its header.
pub fn top_title(a: &wire::Appearance) -> bool {
    a.panel_top_title
}

/// [`top_title`] where a component renders (off outside a page that provides preferences).
pub fn top_title_here() -> bool {
    dioxus::core::Runtime::try_current().is_some()
        && try_consume_context::<PrefsCtx>().is_some_and(|p| top_title(&p.state.read().settings.appearance))
}

/// Whether a finished sub-agent's branch is open by default.
pub fn subagent_open(f: &Folding, running: bool) -> bool {
    running || f.subagents == WhenDone::KeepOpen
}

/// Whether a tool card is open by default: an edit's or a command's card, not at a gate; with
/// "fold when they finish", only until it finishes.
pub fn tool_open(f: &Folding, shows_work: bool, at_gate: bool, finished: bool) -> bool {
    shows_work && !at_gate && !(finished && f.tools == WhenDone::Fold)
}

/// Output over 8 KB always folds; with a line count set, so does output over that many lines.
/// Returns how many lines show while it is folded, or `None` when it shows whole.
pub fn output_fold(f: &Folding, bytes: usize, lines: usize) -> Option<usize> {
    const BYTES: usize = 8 * 1024;
    const LINES: usize = 40;
    match f.output_lines {
        None if bytes > BYTES => Some(LINES),
        None => None,
        Some(n) if bytes > BYTES || lines > n as usize => Some(n.max(1) as usize),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_title_follows_its_setting() {
        let on = wire::Appearance::default();
        let off = wire::Appearance { panel_top_title: false, ..wire::Appearance::default() };
        assert!(top_title(&on));
        assert!(!top_title(&off));
        // Outside a page: off.
        assert!(!top_title_here());
    }

    #[test]
    fn todays_folding_is_the_default_and_a_folders_own_value_wins_there_only() {
        let app = Folding::default();
        // Today: a finished sub-agent folds; a finished edit stays open; thinking folded; 8 KB.
        assert!(!subagent_open(&app, false) && subagent_open(&app, true));
        assert!(tool_open(&app, true, false, true) && !tool_open(&app, false, false, true) && !tool_open(&app, true, true, false));
        assert_eq!(output_fold(&app, 9000, 10), Some(40));
        assert_eq!(output_fold(&app, 2000, 300), None);
        let folders = vec![FolderSettings { path: "/try".into(), fold_subagents: Some(WhenDone::KeepOpen), ..Default::default() }];
        let here = folding_for(&app, &folders, "/try");
        let there = folding_for(&app, &folders, "/other");
        assert!(subagent_open(&here, false));
        assert!(!subagent_open(&there, false));
        // The nearest folder wins: /try's reaches /try/inner; /try/inner/x's own beats it.
        assert!(subagent_open(&folding_for(&app, &folders, "/try/inner"), false));
        let mut deeper = folders.clone();
        deeper.push(FolderSettings { path: "/try/inner/x".into(), fold_subagents: Some(WhenDone::Fold), ..Default::default() });
        assert!(!subagent_open(&folding_for(&app, &deeper, "/try/inner/x/y"), false));
        assert!(!subagent_open(&folding_for(&app, &folders, "/tryother"), false));
        // Folding tool cards when they finish: open while running, closed once done.
        let fold_tools = Folding { tools: WhenDone::Fold, ..Folding::default() };
        assert!(tool_open(&fold_tools, true, false, false) && !tool_open(&fold_tools, true, false, true));
        // A line count: output over it folds to that many lines.
        let lines = Folding { output_lines: Some(5), ..Folding::default() };
        assert_eq!(output_fold(&lines, 200, 6), Some(5));
        assert_eq!(output_fold(&lines, 200, 5), None);
    }
}
