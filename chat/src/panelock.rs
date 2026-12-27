//! Pane lock: while a pane is locked, clicks in
//! the left list, Open… and links never replace what it shows. When one would, its lock pulses and
//! shakes and nothing else happens: no chat opens anywhere, nothing starts, no other pane changes.
//!
//! The rule is one question per intent: which pane would it replace? [`blocked_by`] answers it for the
//! open tab; when that pane is locked, the page drops the intent and shakes that pane's lock. Splitting
//! beside a locked pane (Open…'s Ctrl Enter, Open to the right, a drop on an edge, a fork: turn 104), moving it and closing
//! it are not replacing it, so they go on. Links pick their pane themselves and pass a locked one over
//! (`browser::place`, `open_in_code`). What the pane does inside itself (Code's tree, the browser pane's
//! ← →, an empty pane's chooser) is the pane's own and is not blocked.
//!
//! An explicit choice in the locked pane's own menu (flag `lock-explicit-change`;: "if the user is
//! making an explicit choice that's fine when locked. the lock is to avoid auto changing when sidebar is selected"):
//! [`explicit_choice`] says which changes are that choice, for both the menu (its View items not dimmed) and
//! [`blocked_by`] (not blocked). The pane stays locked after it. With the flag off nothing is explicit, as before.

use crate::model::{ChatIntent, FolderPurpose, AddTarget, PageAction};
use crate::workspace as wsp;
use wire::WorkspaceTab;

/// Whether `pane` currently holds nothing (no chat and no widget).
pub fn is_empty(tab: &WorkspaceTab, pane: &str) -> bool {
    wsp::find(tab, pane).flatten().is_none() && wsp::widget_of(tab, pane).flatten().is_none()
}

/// Whether `i`, changing what `pane` shows, is an explicit choice made in that pane itself, which a lock lets
/// through (`on`: the flag `lock-explicit-change`; off, nothing is). The menu's View items (Change to …, Show
/// another…, Clear view, Choose folder: these intents come from that pane's own UI) are, and so is a kind chosen
/// in an empty pane's own chooser (asked as Change to that kind), as well as picking a folder for a widget in
/// `pane`. And a pick started by the pane's own chooser for `pane` (`choosing_for`: the Open… box its Show
/// another… or its empty chooser's Open… opened, while it is up; the empty chooser's Start new / Chat tile /
/// New chat here) is the same choice. Everything else (the list, Open… opened any other way, links, New chat
/// on a populated pane) is automatic and the lock blocks it.
pub fn explicit_choice(i: &ChatIntent, pane: &str, on: bool, choosing_for: Option<&str>) -> bool {
    if !on {
        return false;
    }
    match i {
        ChatIntent::ChangePane { pane: p, .. }
        | ChatIntent::ClearView { pane: p }
        | ChatIntent::ShowAnother { pane: p }
        | ChatIntent::ChooseFolder { pane: p } => p == pane,
        ChatIntent::FolderPicked {
            purpose: FolderPurpose::Add(AddTarget::Widget(p)) | FolderPurpose::View { pane: p, .. },
            ..
        } => p == pane,
        _ => choosing_for == Some(pane),
    }
}

/// The locked pane `i` would replace in `tab`, if any (the page then drops `i` and shakes that lock); `on` and
/// `choosing_for` as for [`explicit_choice`], whose choices are never blocked. When `on` is true and the target
/// pane is empty (holds no chat and no widget), explicit new-chat initiation and submission (`OpenPicker`,
/// `Act(NewChat)`, `NewChatIn`, `FolderPicked(NewChat)`, `NewSession`) is also allowed so a locked empty pane
/// never deadlocks.
pub fn blocked_by(tab: &WorkspaceTab, i: &ChatIntent, on: bool, choosing_for: Option<&str>) -> Option<String> {
    target(tab, i).filter(|p| {
        if !wsp::locked(tab, p) {
            return false;
        }
        if explicit_choice(i, p, on, choosing_for) {
            return false;
        }
        if on
            && is_empty(tab, p)
            && matches!(
                i,
                ChatIntent::OpenPicker
                    | ChatIntent::Act(PageAction::NewChat)
                    | ChatIntent::NewChatIn { .. }
                    | ChatIntent::FolderPicked { purpose: FolderPurpose::NewChat, .. }
                    | ChatIntent::NewSession { .. }
            )
        {
            return false;
        }
        true
    })
}

/// The pane `i` would replace in `tab`, locked or not (`None`: it replaces none). A pick started by a pane's own
/// chooser (`choosing_for`) is spent by the first intent that has one.
pub fn target(tab: &WorkspaceTab, i: &ChatIntent) -> Option<String> {
    let focused = || tab.focused.clone();
    // A chat shown where it already is changes nothing.
    let shows = |pane: &str, sid: &str| wsp::find(&tab, pane).flatten().as_deref() == Some(sid);
    let target = match i {
        // A click in the list, Alt ↑ ↓, Open…'s Enter, Start, a conversation brought in or read, a
        // sub-agent opened full width: each shows a chat in the focused pane. (A fork opens in a new pane
        // beside the original's and replaces nothing, so it is never blocked: turn 104.)
        ChatIntent::Open { session_id } | ChatIntent::OpenIn { session_id, dir: None } | ChatIntent::StartChat { session_id } => {
            (!shows(&tab.focused, session_id.0.as_ref())).then(focused)
        }
        ChatIntent::ImportChat { .. } | ChatIntent::OpenReadOnly { .. } => Some(focused()),
        ChatIntent::ShowSubagent { right: false, .. } => Some(focused()),
        // A new chat opens in the focused pane: blocked before the picker (and on submit), so nothing is started.
        ChatIntent::OpenPicker
            | ChatIntent::NewChatIn { .. }
            | ChatIntent::Act(PageAction::NewChat)
            | ChatIntent::NewSession { .. } => Some(focused()),
        ChatIntent::FolderPicked { purpose: FolderPurpose::NewChat, .. } => Some(focused()),
        // Open…'s Git or Code of a folder, in the focused pane.
        ChatIntent::ViewFolder { right: false, .. } => Some(focused()),
        // The branch menu's Open of a copy, or its Git view, in the pane it was opened from.
        ChatIntent::OpenGitView { pane, right: false, .. } | ChatIntent::OpenCopy { pane, right: false, .. } => Some(pane.clone()),
        // The pane's own view items: dimmed while it is locked, unless they are its explicit choice (the flag).
        ChatIntent::ChangePane { pane, .. } | ChatIntent::ClearView { pane } | ChatIntent::ShowAnother { pane } | ChatIntent::ChooseFolder { pane } => {
            Some(pane.clone())
        }
        ChatIntent::FolderPicked {
            purpose: FolderPurpose::Add(AddTarget::Widget(pane)) | FolderPurpose::View { pane, .. },
            ..
        } => Some(pane.clone()),
        _ => None,
    };
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::SessionId;
    use wire::{Layout, SplitDir};

    fn tab(locked_a: bool) -> WorkspaceTab {
        let a = Layout::Pane { id: "a".into(), session: Some("s1".into()), widget: None, locked: locked_a };
        let b = Layout::Pane { id: "b".into(), session: None, widget: None, locked: false };
        WorkspaceTab { id: "t".into(), project: None, layout: Layout::Split { dir: SplitDir::Row, ratio: 0.5, a: Box::new(a), b: Box::new(b) }, focused: "a".into(), floats: vec![] }
    }

    #[test]
    fn a_locked_pane_blocks_what_would_replace_it_and_nothing_else() {
        let t = tab(true);
        let sid = |s: &str| SessionId::new(s.to_owned());
        // The list, Open…'s Enter, Start, a new chat: blocked on the locked focused pane.
        for i in [
            ChatIntent::Open { session_id: sid("s2") },
            ChatIntent::OpenIn { session_id: sid("s2"), dir: None },
            ChatIntent::StartChat { session_id: sid("s2") },
            ChatIntent::OpenPicker,
            ChatIntent::Act(PageAction::NewChat),
            ChatIntent::ClearView { pane: "a".into() },
        ] {
            assert_eq!(blocked_by(&t, &i, false, None).as_deref(), Some("a"), "{i:?}");
        }
        // Its own chat again, a split beside it (Ctrl Enter), a fork (a new pane beside it),
        // its close, another pane's view: not blocked.
        for i in [
            ChatIntent::ForkChat { session_id: sid("s1") },
            ChatIntent::ForkChat { session_id: sid("s2") },
            ChatIntent::Open { session_id: sid("s1") },
            ChatIntent::StartChat { session_id: sid("s1") },
            ChatIntent::OpenIn { session_id: sid("s2"), dir: Some(SplitDir::Row) },
            ChatIntent::PaneSplit { pane: "a".into(), dir: SplitDir::Column },
            ChatIntent::PaneClose { pane: "a".into() },
            ChatIntent::ClearView { pane: "b".into() },
        ] {
            assert_eq!(blocked_by(&t, &i, false, None), None, "{i:?}");
        }
        // Unlocked, nothing is blocked.
        let u = tab(false);
        assert_eq!(blocked_by(&u, &ChatIntent::Open { session_id: sid("s2") }, false, None), None);
        // The focused pane unlocked, another locked: a list click goes to the focused one as before.
        let mut f = tab(true);
        f.focused = "b".into();
        assert_eq!(blocked_by(&f, &ChatIntent::Open { session_id: sid("s2") }, false, None), None);
    }

    #[test]
    fn with_the_flag_the_panes_own_menu_changes_it_and_nothing_automatic_does() {
        let t = tab(true);
        let sid = |s: &str| SessionId::new(s.to_owned());
        let menu = [
            ChatIntent::ChangePane { pane: "a".into(), to: "git".into() },
            ChatIntent::ChangePane { pane: "a".into(), to: "code".into() },
            ChatIntent::ShowAnother { pane: "a".into() },
            ChatIntent::ClearView { pane: "a".into() },
            ChatIntent::ChooseFolder { pane: "a".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::Add(AddTarget::Widget("a".into())), path: "/x".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::View { pane: "a".into(), kind: wire::WidgetKind::new("git") }, path: "/x".into() },
        ];
        let automatic = [
            ChatIntent::Open { session_id: sid("s2") },
            ChatIntent::OpenIn { session_id: sid("s2"), dir: None },
            ChatIntent::StartChat { session_id: sid("s2") },
            ChatIntent::OpenPicker,
            ChatIntent::Act(PageAction::NewChat),
        ];
        // Flag off: exactly as before, the menu's view items blocked too.
        for i in menu.iter().chain(automatic.iter()) {
            assert!(!explicit_choice(i, "a", false, None), "{i:?}");
            assert_eq!(blocked_by(&t, i, false, None).as_deref(), Some("a"), "{i:?}");
            assert_eq!(blocked_by(&t, i, false, Some("a")).as_deref(), Some("a"), "{i:?}");
        }
        // Flag on: the menu's view items go through; the list, Open…, New chat, a folder pill don't.
        for i in &menu {
            assert!(explicit_choice(i, "a", true, None), "{i:?}");
            assert_eq!(blocked_by(&t, i, true, None), None, "{i:?}");
        }
        for i in &automatic {
            assert!(!explicit_choice(i, "a", true, None), "{i:?}");
            assert_eq!(blocked_by(&t, i, true, None).as_deref(), Some("a"), "{i:?}");
        }
        // Another pane's menu item is not this pane's choice.
        assert!(!explicit_choice(&ChatIntent::ClearView { pane: "b".into() }, "a", true, None));
        // Show another…'s Open… for this pane: what is picked there goes in; for another pane, it does not.
        assert_eq!(blocked_by(&t, &ChatIntent::OpenIn { session_id: sid("s2"), dir: None }, true, Some("a")), None);
        assert_eq!(blocked_by(&t, &ChatIntent::OpenIn { session_id: sid("s2"), dir: None }, true, Some("b")).as_deref(), Some("a"));
        // The empty pane's chooser: its Open…'s pick and its Start new, for this pane, go in.
        assert_eq!(blocked_by(&t, &ChatIntent::NewChatIn { folder: "/x".into() }, true, Some("a")), None);
        assert_eq!(blocked_by(&t, &ChatIntent::NewChatIn { folder: "/x".into() }, false, Some("a")).as_deref(), Some("a"));
        assert_eq!(blocked_by(&t, &ChatIntent::NewChatIn { folder: "/x".into() }, true, None).as_deref(), Some("a"));
        // What spends such a pick: the first intent that would replace a pane.
        assert_eq!(target(&t, &ChatIntent::OpenIn { session_id: sid("s2"), dir: None }).as_deref(), Some("a"));
        assert_eq!(target(&t, &ChatIntent::EnsureLog { session_id: sid("s2") }), None);
        // The pane stays locked: choosing changes what it shows, never the lock.
        let mut c = tab(true);
        wsp::set_widget(&mut c, "a", Some(wire::PaneWidget { kind: wire::WidgetKind::new("git"), folder: "/x".into(), open: vec![], at: None }));
        assert!(wsp::locked(&c, "a"));
        wsp::set_session(&mut c, "a", None);
        wsp::set_widget(&mut c, "a", None);
        assert!(wsp::locked(&c, "a"));
    }

    #[test]
    fn the_lock_moves_with_what_the_pane_shows_and_survives_the_saved_layout() {
        let mut t = tab(true);
        // A swap (a pane dropped on another's middle) takes the lock along with the chat.
        wsp::move_pane(&mut t, "a", "b", None);
        assert!(!wsp::locked(&t, "a") && wsp::locked(&t, "b"));
        assert_eq!(wsp::find(&t, "b").flatten().as_deref(), Some("s1"));
        // A split keeps it on the pane split; the new pane is not locked.
        let n = wsp::split(&mut t, "b", SplitDir::Column, None, false).unwrap();
        assert!(wsp::locked(&t, "b") && !wsp::locked(&t, &n));
        assert_eq!(wsp::locked_panes(&t), vec!["b".to_owned()]);
        // Kept with the layout: written only when on, read back as it was.
        let j = serde_json::to_string(&t.layout).unwrap();
        assert_eq!(j.matches("\"locked\":true").count(), 1, "{j}");
        assert!(!j.contains("\"locked\":false"), "{j}");
        let back: Layout = serde_json::from_str(&j).unwrap();
        assert_eq!(back, t.layout);
        // A layout saved before the lock existed reads as unlocked.
        let old: Layout = serde_json::from_str(r#"{"kind":"pane","id":"x","session":null}"#).unwrap();
        assert!(!wsp::locked(&old, "x"));
        // The last pane closed empties and unlocks.
        let mut one = Layout::Pane { id: "x".into(), session: Some("s".into()), widget: None, locked: true };
        wsp::close(&mut one, "x");
        assert!(!wsp::locked(&one, "x"));
    }

    #[test]
    fn locked_empty_pane_allows_explicit_new_chat_and_widget_folder_while_blocking_sidebar_clicks() {
        let mut t = tab(true);
        // Empty locked pane "a" (no session, no widget), still focused & locked.
        wsp::set_session(&mut t, "a", None);
        wsp::set_widget(&mut t, "a", None);
        assert!(wsp::locked(&t, "a"));
        assert!(is_empty(&t, "a"));
        let sid = |s: &str| SessionId::new(s.to_owned());

        let new_session = ChatIntent::NewSession {
            folder: "/proj".into(),
            agent: wire::AgentId("standin".into()),
            project: None,
        };
        let new_chat_intents = [
            ChatIntent::OpenPicker,
            ChatIntent::Act(PageAction::NewChat),
            ChatIntent::NewChatIn { folder: "/proj".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::NewChat, path: "/proj".into() },
            new_session.clone(),
            ChatIntent::ChooseFolder { pane: "a".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::Add(AddTarget::Widget("a".into())), path: "/proj".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::View { pane: "a".into(), kind: wire::WidgetKind::new("code") }, path: "/proj".into() },
        ];
        // Flag ON: all explicit new-chat & widget-folder choices go through on locked empty pane.
        for i in &new_chat_intents {
            assert_eq!(blocked_by(&t, i, true, None), None, "flag ON empty locked pane must allow {i:?}");
        }
        // Flag OFF: 100% preserved — all blocked!
        for i in &new_chat_intents {
            assert_eq!(blocked_by(&t, i, false, None).as_deref(), Some("a"), "flag OFF must still block {i:?}");
        }
        // Sidebar clicks remain blocked even on a locked empty pane (unless choosing_for == Some("a")).
        for i in [
            ChatIntent::Open { session_id: sid("s2") },
            ChatIntent::OpenIn { session_id: sid("s2"), dir: None },
            ChatIntent::StartChat { session_id: sid("s2") },
        ] {
            assert_eq!(blocked_by(&t, &i, true, None).as_deref(), Some("a"), "sidebar click must shake lock on empty pane: {i:?}");
            assert_eq!(blocked_by(&t, &i, true, Some("a")), None, "explicit Open… pick for pane must go through: {i:?}");
        }
        // Locked POPULATED pane still blocks top-bar + New chat / OpenPicker / NewChatIn / NewSession without choosing_for.
        let pop = tab(true);
        assert!(!is_empty(&pop, "a"));
        for i in [
            ChatIntent::OpenPicker,
            ChatIntent::Act(PageAction::NewChat),
            ChatIntent::NewChatIn { folder: "/proj".into() },
            ChatIntent::FolderPicked { purpose: FolderPurpose::NewChat, path: "/proj".into() },
            new_session.clone(),
        ] {
            assert_eq!(blocked_by(&pop, &i, true, None).as_deref(), Some("a"), "populated locked pane must block {i:?}");
            assert_eq!(blocked_by(&pop, &i, true, Some("a")), None, "populated locked pane explicit own choice must allow {i:?}");
        }
        // Floating locked empty pane follows the exact same allowlist.
        let mut fl = tab(false);
        fl.floats.push(wire::Float {
            id: "f1".into(),
            layout: Layout::Pane { id: "fp".into(), session: None, widget: None, locked: true },
            x: 0.1,
            y: 0.1,
            w: 0.4,
            h: 0.5,
            z: 1,
            from: None,
        });
        fl.focused = "fp".into();
        assert!(wsp::locked(&fl, "fp") && is_empty(&fl, "fp"));
        assert_eq!(blocked_by(&fl, &new_session, true, None), None);
        assert_eq!(blocked_by(&fl, &ChatIntent::OpenPicker, true, None), None);
        assert_eq!(blocked_by(&fl, &ChatIntent::Open { session_id: sid("s2") }, true, None).as_deref(), Some("fp"));
    }

    #[test]
    fn open_rolled_is_never_blocked_by_pane_lock() {
        let t = tab(true);
        let sid = |s: &str| SessionId::new(s.to_owned());
        let roll_same = ChatIntent::OpenRolled { old_session_id: Some(sid("s1")), new_session_id: sid("s2") };
        let roll_other = ChatIntent::OpenRolled { old_session_id: None, new_session_id: sid("s2") };
        assert_eq!(blocked_by(&t, &roll_same, true, None), None);
        assert_eq!(blocked_by(&t, &roll_same, false, None), None);
        assert_eq!(blocked_by(&t, &roll_other, true, None), None);
    }
}
