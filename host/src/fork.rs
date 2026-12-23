//! Fork a chat: the rules that are the same for every agent. How an agent
//! forks is its own (its entry's `fork` slot, `agent/mod.rs`); the host asks each with ACP's
//! `session/fork` (`agents.rs`, `Open::Fork`) and keeps the fork's entry (`HostState::fork`).
//!
//! - **Its name:** the original's shown name + " (fork)"; a second fork of the same chat " (fork 2)",
//!   and so on. It is renamed as any chat.
//! - **Its place:** right under the original in the list until either has a new turn
//!   (`ForkParent::under`, cleared when either starts working); then by last activity, as every chat.
//! - **The memory:** a fork is sent as any conversation is, at its turns' ends and by the sweep, its
//!  copied history with it (everything the UI shows goes to the memory).
//!   The store fingerprints a conversation it already holds; that is its work, not the chat's.

use std::collections::HashSet;

use wire::SessionEntry;

/// The fork's name: `earlier` is how many forks of the same chat there are already.
pub fn name(original: &str, earlier: usize) -> String {
    match earlier {
        0 => format!("{original} (fork)"),
        n => format!("{original} (fork {})", n + 1),
    }
}

/// Every fork still held under its original goes right under it (the newest first); everything else
/// keeps its order. A fork whose original isn't listed keeps its place.
pub fn place(list: &mut Vec<SessionEntry>) {
    let ids: HashSet<String> = list.iter().map(|e| e.session_id.0.to_string()).collect();
    let held_under = |e: &SessionEntry| -> Option<String> {
        let p = e.parent.as_ref().filter(|p| p.under)?;
        let pid = p.session_id.0.to_string();
        (ids.contains(&pid) && pid != e.session_id.0.as_ref()).then_some(pid)
    };
    if !list.iter().any(|e| held_under(e).is_some()) {
        return;
    }
    let (mut held, rest): (Vec<SessionEntry>, Vec<SessionEntry>) = std::mem::take(list).into_iter().partition(|e| held_under(e).is_some());
    held.sort_by(|a, b| b.parent.as_ref().map(|p| &p.at).cmp(&a.parent.as_ref().map(|p| &p.at)));
    fn put(e: SessionEntry, held: &mut Vec<SessionEntry>, out: &mut Vec<SessionEntry>) {
        let id = e.session_id.clone();
        out.push(e);
        let mut i = 0;
        while i < held.len() {
            if held[i].parent.as_ref().is_some_and(|p| p.session_id == id) {
                let k = held.remove(i);
                put(k, held, out);
            } else {
                i += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(rest.len() + held.len());
    for e in rest {
        put(e, &mut held, &mut out);
    }
    out.extend(held);
    *list = out;
}

/// A chat started working (a new turn): it and every fork held under it go by activity from now on.
/// Returns whether anything changed.
pub fn release(list: &mut [SessionEntry], session: &str) -> bool {
    let mut changed = false;
    for e in list.iter_mut() {
        let mine = e.session_id.0.as_ref() == session;
        if let Some(p) = e.parent.as_mut().filter(|p| p.under) {
            if mine || p.session_id.0.as_ref() == session {
                p.under = false;
                changed = true;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::SessionId;
    use wire::ForkParent;

    fn entry(id: &str, parent: Option<(&str, &str, bool)>) -> SessionEntry {
        let mut e: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": id, "agent": "claude", "kind": "claude",
            "folder": { "path": "/f", "name": "f", "display": "/f", "branch": null },
            "title": null, "state": "idle", "updated_at": "2026-10-23T10:00:00Z"
        }))
        .unwrap();
        e.parent = parent.map(|(p, at, under)| ForkParent { session_id: SessionId::new(p.to_owned()), name: "x".into(), at: at.into(), seq: 4, under });
        e
    }

    fn order(l: &[SessionEntry]) -> Vec<String> {
        l.iter().map(|e| e.session_id.0.to_string()).collect()
    }

    #[test]
    fn a_fork_is_named_after_its_original_and_counted() {
        assert_eq!(name("Round Table", 0), "Round Table (fork)");
        assert_eq!(name("Round Table", 1), "Round Table (fork 2)");
        assert_eq!(name("Round Table", 2), "Round Table (fork 3)");
    }

    #[test]
    fn a_fork_sits_under_its_original_until_either_has_a_new_turn() {
        // The original was touched to the top; its forks (the newest first) follow it.
        let mut l = vec![
            entry("a", None),
            entry("f1", Some(("o", "2026-10-23T10:01:00Z", true))),
            entry("o", None),
            entry("b", None),
            entry("f2", Some(("o", "2026-10-23T10:02:00Z", true))),
        ];
        place(&mut l);
        assert_eq!(order(&l), ["a", "o", "f2", "f1", "b"]);
        // A fork of a fork goes under its own original.
        l.push(entry("g", Some(("f1", "2026-10-23T10:03:00Z", true))));
        place(&mut l);
        assert_eq!(order(&l), ["a", "o", "f2", "f1", "g", "b"]);
        // The fork has a turn: it and its original go by activity again (it was touched to the top).
        assert!(release(&mut l, "f1"));
        let f1 = l.remove(3);
        l.insert(0, f1);
        place(&mut l);
        assert_eq!(order(&l), ["f1", "a", "o", "f2", "g", "b"]);
        // The original has a turn: its other fork is released too.
        assert!(release(&mut l, "o"));
        assert!(l.iter().all(|e| e.parent.as_ref().is_none_or(|p| !p.under)));
        assert!(!release(&mut l, "b"));
        // A fork whose original isn't listed keeps its place.
        let mut lone = vec![entry("x", None), entry("f", Some(("gone", "2026-10-23T10:00:00Z", true)))];
        place(&mut lone);
        assert_eq!(order(&lone), ["x", "f"]);
    }
}
