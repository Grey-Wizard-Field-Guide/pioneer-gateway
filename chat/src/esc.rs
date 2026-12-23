//! Escape: one press pauses, two stop everything (`spike-the-agent-chat-esc.md`).
//!
//! - Escape closes what is open first (a moving pane, the preview, the sheet, dictation, popups, the
//!   `@` menu, recall), each where it is handled, and those keep the key: one press closes them only.
//! - With nothing open and a message of the person's own queued, one press takes the latest back into
//!   the box (text and attachments), for editing or holding. Nothing stops.
//! - With nothing queued and the focused chat working, one press stops nothing: it arms, and a hint
//!   above the box says "Esc again to stop all" for [`WINDOW_MS`].
//! - A second press while the hint shows, on the same chat, stops the turn and its sub-agents (Cancel,
//!   as the Stop button). Background commands keep running, as they do after Stop (composer.rs, model.rs).
//! - The pair rule: the second press counts only when the press just before it was the one that
//!   armed. A press that closed something or took a message back starts a new count. The page counts
//!   every Escape the window sees ([`Armed::press`]), so a press some popup kept for itself still
//!   breaks the pair.

use agent_client_protocol_schema::v1::SessionId;
use dioxus::prelude::*;

/// How long the hint shows and the first press waits for the second.
pub const WINDOW_MS: f64 = 1000.0;

/// The press that armed: which chat it was on, its number among the window's Escape presses, and when
/// (`Date.now()`, ms).
#[derive(Clone, Debug, PartialEq)]
pub struct Armed {
    pub session: SessionId,
    pub press: u64,
    pub at: f64,
}

/// The page's arm, shared with every message box (`use_context_provider` in the page).
#[derive(Clone, Copy, PartialEq)]
pub struct EscArmed(pub Signal<Option<Armed>>);

/// What a press of Escape does once nothing open took it.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    /// Nothing to take back and nothing working: nothing.
    Nothing,
    /// The latest queued message of the person's own (its index in the queue) goes back into the box.
    TakeBack(usize),
    /// The first press on a working chat: the hint, armed.
    Arm(Armed),
    /// The second press while the hint shows: stop all.
    Stop(SessionId),
}

/// One press: the arm as it stands, the focused chat, whether it is working, the queued message it
/// would take back (if any), this press's number and now.
pub fn press(armed: Option<&Armed>, focused: Option<&SessionId>, running: bool, queued: Option<usize>, n: u64, now: f64) -> Press {
    let Some(s) = focused else { return Press::Nothing };
    if let Some(i) = queued {
        return Press::TakeBack(i);
    }
    if !running {
        return Press::Nothing;
    }
    match armed {
        Some(a) if &a.session == s && a.press + 1 == n && now - a.at <= WINDOW_MS => Press::Stop(s.clone()),
        _ => Press::Arm(Armed { session: s.clone(), press: n, at: now }),
    }
}

/// The latest queued message that is the person's own and still waits: not told mid-turn, not mail.
pub fn latest_own(mid: &[bool], mail: &[Option<String>]) -> Option<usize> {
    (0..mid.len()).rev().find(|&i| !mid[i] && mail.get(i).is_none_or(|m| m.is_none()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str) -> SessionId {
        SessionId::new(id)
    }

    #[test]
    fn one_press_on_a_working_chat_arms_and_the_next_press_within_the_hint_stops_all() {
        let first = press(None, Some(&s("a")), true, None, 1, 1000.0);
        assert_eq!(first, Press::Arm(Armed { session: s("a"), press: 1, at: 1000.0 }));
        let Press::Arm(armed) = first else { unreachable!() };
        assert_eq!(press(Some(&armed), Some(&s("a")), true, None, 2, 1400.0), Press::Stop(s("a")));
        assert_eq!(press(Some(&armed), Some(&s("a")), true, None, 2, 2000.0), Press::Stop(s("a")));
    }

    #[test]
    fn a_second_press_too_late_on_another_chat_or_after_another_press_is_a_first_press_again() {
        let armed = Armed { session: s("a"), press: 1, at: 1000.0 };
        assert_eq!(press(Some(&armed), Some(&s("a")), true, None, 2, 2001.0), Press::Arm(Armed { session: s("a"), press: 2, at: 2001.0 }));
        assert_eq!(press(Some(&armed), Some(&s("b")), true, None, 2, 1200.0), Press::Arm(Armed { session: s("b"), press: 2, at: 1200.0 }));
        // A press between (one a menu kept to close itself) breaks the pair.
        assert_eq!(press(Some(&armed), Some(&s("a")), true, None, 3, 1300.0), Press::Arm(Armed { session: s("a"), press: 3, at: 1300.0 }));
    }

    #[test]
    fn a_queued_message_is_taken_back_and_nothing_stops_or_arms() {
        let armed = Armed { session: s("a"), press: 1, at: 1000.0 };
        assert_eq!(press(None, Some(&s("a")), true, Some(2), 1, 1000.0), Press::TakeBack(2));
        assert_eq!(press(Some(&armed), Some(&s("a")), true, Some(0), 2, 1200.0), Press::TakeBack(0));
        assert_eq!(press(None, Some(&s("a")), false, Some(0), 1, 1000.0), Press::TakeBack(0));
    }

    #[test]
    fn nothing_working_or_no_chat_does_nothing() {
        let armed = Armed { session: s("a"), press: 1, at: 1000.0 };
        assert_eq!(press(Some(&armed), Some(&s("a")), false, None, 2, 1200.0), Press::Nothing);
        assert_eq!(press(None, None, true, Some(0), 1, 1200.0), Press::Nothing);
    }

    #[test]
    fn the_latest_own_message_skips_told_and_mail() {
        assert_eq!(latest_own(&[false, false, true], &[None, None, None]), Some(1));
        assert_eq!(latest_own(&[false, false], &[None, Some("core".into())]), Some(0));
        assert_eq!(latest_own(&[true], &[None]), None);
        assert_eq!(latest_own(&[], &[]), None);
    }
}
