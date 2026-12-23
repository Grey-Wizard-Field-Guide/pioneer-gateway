//! File heat, the page's side: which heat is shown, how hot a file and a folder are, and
//! how that is drawn behind a row's lines, icon and name.
//!
//! One neutral colour (`--color-heat`), no colour per agent; strength by lines changed on a log
//! scale, the same everywhere (a file reads the same in Code, Git and the review). The strongest is
//! a faint background, so every name stays readable on it.

use std::collections::HashMap;

use dioxus::prelude::*;
use wire::FolderHeat;

/// Which heat: every uncommitted line, or recent activity fading over minutes. Both, switchable
/// ("optional one is a no go").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeatMode {
    #[default]
    CheckIn,
    Recent,
}

impl HeatMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::CheckIn => "checkin",
            Self::Recent => "recent",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::CheckIn => "Since check-in",
            Self::Recent => "Last few minutes",
        }
    }
    fn from_key(k: &str) -> Self {
        if k == "recent" { Self::Recent } else { Self::CheckIn }
    }
}

/// The heat chosen, one for the whole page (Code, Git and the review switch together), kept in this
/// browser.
#[derive(Clone, Copy)]
pub struct HeatPick(pub Signal<HeatMode>);

const KEY: &str = "agent-chat.heat";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

/// The heat last chosen in this browser.
pub fn kept_mode() -> HeatMode {
    storage().and_then(|s| s.get_item(KEY).ok().flatten()).map(|k| HeatMode::from_key(&k)).unwrap_or_default()
}

pub fn keep_mode(m: HeatMode) {
    if let Some(s) = storage() {
        let _ = s.set_item(KEY, m.key());
    }
}

/// The page's pick, or one of its own where no page provides it.
pub fn use_heat_mode() -> Signal<HeatMode> {
    let local = use_signal(kept_mode);
    try_use_context::<HeatPick>().map(|p| p.0).unwrap_or(local)
}

/// Lines at which a file is as hot as it gets.
pub const FULL: f64 = 400.0;
/// Recent heat below this is nothing (an edit all but faded).
const FLOOR: f64 = 0.05;

/// 0 (plain) to 1 (as hot as it gets), on a log scale of lines.
pub fn level(lines: f64) -> f64 {
    if lines < FLOOR {
        return 0.0;
    }
    ((1.0 + lines).ln() / (1.0 + FULL).ln()).clamp(0.0, 1.0)
}

/// The background's opacity for a level: faint at least, never more than about a quarter.
pub fn alpha(level: f64) -> f64 {
    if level <= 0.0 { 0.0 } else { 0.06 + 0.2 * level }
}

/// Each changed file's lines in this kind of heat, by `prefix/path` (a project view's root name as
/// the prefix, "" for a single folder), and every folder above it the sum of its files.
pub fn by_path(h: &FolderHeat, mode: HeatMode, prefix: &str) -> HashMap<String, f64> {
    let mut out: HashMap<String, f64> = HashMap::new();
    for f in &h.files {
        let v = match mode {
            HeatMode::CheckIn => (f.added + f.removed) as f64,
            HeatMode::Recent => f.recent,
        };
        if v < FLOOR {
            continue;
        }
        let full = if prefix.is_empty() { f.path.clone() } else { format!("{prefix}/{}", f.path) };
        *out.entry(full.clone()).or_default() += v;
        let mut dir = full.as_str();
        while let Some(i) = dir.rfind('/') {
            dir = &dir[..i];
            *out.entry(dir.to_owned()).or_default() += v;
        }
    }
    out
}

/// Each changed file's lines in this kind of heat by its absolute path (the review's files).
pub fn by_abs(h: &FolderHeat, mode: HeatMode) -> HashMap<String, f64> {
    by_path(h, mode, h.top.trim_end_matches('/'))
}

/// The heat behind a row: the row's first child, absolute, under its lines, icon and name (which
/// sit at `z-[1]`). Nothing for a plain row.
#[component]
pub fn HeatBack(lines: f64) -> Element {
    let l = level(lines);
    if l <= 0.0 {
        return rsx! {};
    }
    let a = alpha(l);
    rsx! { span { class: "file-heat", "aria-hidden": "true", style: "opacity: {a:.3}" } }
}

/// The row's heat as data, for the checks: lines (rounded) and level.
pub fn attrs(lines: f64) -> (String, String) {
    let l = level(lines);
    if l <= 0.0 { (String::new(), String::new()) } else { (format!("{:.1}", lines), format!("{l:.3}")) }
}

/// The switch between the two kinds, as the mockup draws it.
#[component]
pub fn HeatSwitch(mode: Signal<HeatMode>) -> Element {
    rsx! {
        span { class: "heat-switch inline-flex shrink-0 border border-line2 rounded-[7px] overflow-hidden text-[11.5px]", role: "group", "aria-label": "File heat",
            for m in [HeatMode::CheckIn, HeatMode::Recent] {
                {
                    let on = mode() == m;
                    rsx! {
                        button { key: "{m.key()}", class: if on { "heat-mode px-2.5 py-[3px] bg-raised text-fg-strong cursor-pointer whitespace-nowrap" } else { "heat-mode px-2.5 py-[3px] text-faint hover:text-fg cursor-pointer whitespace-nowrap" },
                            "data-mode": "{m.key()}", "aria-pressed": if on { "true" } else { "false" },
                            title: if m == HeatMode::CheckIn { "Heat by every line changed since the last commit" } else { "Heat by recent edits, fading as the minutes pass" },
                            onclick: move |e| { e.stop_propagation(); mode.set(m); keep_mode(m); },
                            "{m.label()}"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::FileHeat;

    #[test]
    fn folders_add_up_their_files_and_the_scale_is_one_for_all() {
        let h = FolderHeat {
            repo: true,
            top: "/r".into(),
            fade_secs: 300,
            files: vec![
                FileHeat { path: "docs/spikes/a.md".into(), added: 158, removed: 2, recent: 0.0 },
                FileHeat { path: "docs/b.md".into(), added: 37, removed: 16, recent: 12.5 },
                FileHeat { path: "README.md".into(), added: 0, removed: 0, recent: 0.0 },
            ],
        };
        let c = by_path(&h, HeatMode::CheckIn, "");
        assert_eq!(c["docs/spikes/a.md"], 160.0);
        assert_eq!(c["docs/spikes"], 160.0);
        assert_eq!(c["docs"], 213.0);
        assert!(!c.contains_key("README.md"));
        let r = by_path(&h, HeatMode::Recent, "ph");
        assert_eq!(r.get("ph/docs/b.md"), Some(&12.5));
        assert_eq!(r.get("ph/docs"), Some(&12.5));
        assert_eq!(r.get("ph"), Some(&12.5));
        assert!(!r.contains_key("ph/docs/spikes/a.md"));
        // Hotter is stronger, never past a faint quarter.
        assert_eq!(level(0.0), 0.0);
        assert!(level(5.0) < level(50.0) && level(50.0) < level(400.0));
        assert_eq!(level(10_000.0), 1.0);
        assert!(alpha(1.0) <= 0.26 + 1e-9 && alpha(level(1.0)) >= 0.06);
    }
}
