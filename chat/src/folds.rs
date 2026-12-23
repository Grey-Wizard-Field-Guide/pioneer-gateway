//! Which cards the person opened or closed in one chat, keyed by each card's stable id.
//!
//! The thread is virtualised: a row leaves the DOM when it scrolls more than ten rows out of view,
//! and when a card above it changes height. Open/closed state held by the row (a component signal,
//! or a `<details>` element's own `open`) went back to its default every time the row came back.
//! It lives here instead, in the session's log, and in the page's local storage per chat, so it
//! survives scrolling, older pages, streaming, switching chats or panes, and a reload.
//!
//! **The key.** A row's key is the host's sequence number of the event that made it: the
//! transcript of record numbers every event once, so the number is unique in the chat and the same
//! after a reload or an older page (the page's own row ids are counters, renumbered on every load).
//! A row the page drew itself has no number; it falls back to its row id (that row is the person's
//! prompt, which has no folds). One row can hold several folds, so the key names the part too:
//! `"<seq>:card"`, `"<seq>:input"`, `"<seq>:output"`, `"<seq>:page"`, `"<seq>:thought"`, `"<seq>:sub"`.
//!
//! Only folds the person touched are kept; every other card keeps its default.

use std::collections::HashMap;

/// One fold's key: the row's key and the part of the row.
pub fn key(first_seq: Option<u64>, row_id: u64, part: &str) -> String {
    match first_seq {
        Some(s) => format!("{s}:{part}"),
        None => format!("r{row_id}:{part}"),
    }
}

/// The folds the person touched in one chat. A value is a fold's state: 0 closed, 1 open; for an
/// output's pager, 0 collapsed and p + 1 for page p.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Folds {
    map: HashMap<String, u32>,
}

impl Folds {
    /// Whether the fold is open: the person's choice, else `default`.
    pub fn open(&self, key: &str, default: bool) -> bool {
        self.map.get(key).map(|v| *v != 0).unwrap_or(default)
    }

    pub fn set_open(&mut self, key: &str, open: bool) {
        self.map.insert(key.to_owned(), open as u32);
    }

    /// The pager's page: `None` collapsed (the default), `Some(p)` showing page p.
    pub fn page(&self, key: &str) -> Option<usize> {
        self.map.get(key).and_then(|v| v.checked_sub(1)).map(|p| p as usize)
    }

    pub fn set_page(&mut self, key: &str, page: Option<usize>) {
        self.map.insert(key.to_owned(), page.map(|p| p as u32 + 1).unwrap_or(0));
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// As stored in local storage: a JSON object of key to value.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.map).unwrap_or_default()
    }

    /// From local storage; anything unreadable is no folds.
    pub fn from_json(s: &str) -> Self {
        Self { map: serde_json::from_str(s).unwrap_or_default() }
    }
}

/// The local storage key for one chat's folds.
pub fn storage_key(session_id: &str) -> String {
    format!("agent-chat.folds.{session_id}")
}

/// One chat's folds from the page's local storage (none outside the browser).
pub fn load(session_id: &str) -> Folds {
    #[cfg(target_arch = "wasm32")]
    {
        let stored = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|s| s.get_item(&storage_key(session_id)).ok().flatten());
        if let Some(s) = stored {
            return Folds::from_json(&s);
        }
    }
    let _ = session_id;
    Folds::default()
}

/// Keep one chat's folds in the page's local storage.
pub fn save(session_id: &str, folds: &Folds) {
    #[cfg(target_arch = "wasm32")]
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(&storage_key(session_id), &folds.to_json());
    }
    let _ = (session_id, folds);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_fold_is_its_own_and_untouched_folds_keep_their_default() {
        let mut f = Folds::default();
        // Two tool cards, one open by default (a command's output), one closed.
        let a = key(Some(12), 7, "card");
        let b = key(Some(14), 8, "card");
        assert!(f.open(&a, true));
        assert!(!f.open(&b, false));
        // Closing one leaves the other at its default, and the same row's other parts too.
        f.set_open(&a, false);
        assert!(!f.open(&a, true));
        assert!(!f.open(&b, false));
        assert!(f.open(&b, true));
        assert!(!f.open(&key(Some(12), 7, "input"), false));
        assert!(f.open(&key(Some(12), 7, "output"), true));
        f.set_open(&b, true);
        assert!(f.open(&b, false));
        assert!(!f.open(&a, true));
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn the_key_is_the_event_not_the_row_id() {
        // The same card after a reload or an older page: another row id, the same event.
        assert_eq!(key(Some(31), 4, "card"), key(Some(31), 90, "card"));
        // Two cards the same row id could have had in two loads are still two keys.
        assert_ne!(key(Some(31), 4, "card"), key(Some(32), 4, "card"));
        // Parts of one row are apart.
        assert_ne!(key(Some(31), 4, "card"), key(Some(31), 4, "input"));
        // A row with no event falls back to its row id, never a number an event could have.
        assert_ne!(key(None, 31, "card"), key(Some(31), 31, "card"));
    }

    #[test]
    fn pages_and_storage_round_trip() {
        let mut f = Folds::default();
        let out = key(Some(40), 3, "page");
        assert_eq!(f.page(&out), None);
        f.set_page(&out, Some(0));
        assert_eq!(f.page(&out), Some(0));
        f.set_page(&out, Some(2));
        f.set_open(&key(Some(16), 2, "thought"), true);
        let back = Folds::from_json(&f.to_json());
        assert_eq!(back, f);
        assert_eq!(back.page(&out), Some(2));
        f.set_page(&out, None);
        assert_eq!(f.page(&out), None);
        assert_eq!(Folds::from_json("not json"), Folds::default());
        assert_eq!(storage_key("01a1"), "agent-chat.folds.01a1");
    }
}
