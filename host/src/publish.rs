//! Tracks what each page holds of the session list and publishes only incremental diffs.
//!
//! Every change to one chat used to send every window the whole list (133 chats, 4.3 MB, 2.8 MB of it each
//! chat's copy of its agent's commands). Now the Gateway keeps the list as it last sent it; a change sends
//! `host/sessions_changed` with only the entries that differ from it, where each now is, and the chats gone.
//! The whole list goes only on connect (`host/sessions`, with its revision: a page drops a change at or below
//! it). Commands and options go under a key made from their content, once: in the whole list, and in a change
//! only when a chat's key is not the one it had.

use std::collections::HashMap;

use wire::acp::v1::SessionId;
use wire::{ChangedEntry, SessionEntry, SessionsChanged, SessionsFull, SharedLists};

/// The list as every page holds it now.
#[derive(Default)]
pub struct Published {
    /// Set by the first whole list sent (no page holds anything before it).
    init: bool,
    rev: u64,
    entries: HashMap<SessionId, SessionEntry>,
    order: Vec<SessionId>,
}

impl Published {
    /// What changed between what the pages hold and `list`, as one message (`None`: nothing). Afterwards
    /// the pages hold `list`.
    pub fn diff(&mut self, list: &[SessionEntry]) -> Option<SessionsChanged> {
        if !self.init {
            return None;
        }
        let now: std::collections::HashSet<&SessionId> = list.iter().map(|e| &e.session_id).collect();
        let removed: Vec<SessionId> = self.order.iter().filter(|s| !now.contains(s)).cloned().collect();
        // The order the page will have once it places each changed entry after the one before it.
        let mut placed: Vec<SessionId> = self.order.iter().filter(|s| now.contains(s)).cloned().collect();
        let mut lists = SharedLists::default();
        let mut changed = Vec::new();
        let mut before: Option<&SessionId> = None;
        for e in list {
            let old = self.entries.get(&e.session_id);
            if old != Some(e) {
                // A key the page holds already: the same one this chat had.
                let had_c = old.and_then(SessionEntry::commands_key);
                let had_o = old.and_then(SessionEntry::options_key);
                let entry = e.to_wire(&mut lists, |k| had_c.as_deref() == Some(k) || had_o.as_deref() == Some(k));
                changed.push(ChangedEntry { entry, after: before.cloned() });
                wire::place_after(&mut placed, e.session_id.clone(), before, |s| s);
                self.entries.insert(e.session_id.clone(), e.clone());
            }
            before = Some(&e.session_id);
        }
        for s in &removed {
            self.entries.remove(s);
        }
        let order: Vec<SessionId> = list.iter().map(|e| e.session_id.clone()).collect();
        let order_needed = placed != order;
        self.order = order;
        if changed.is_empty() && removed.is_empty() && !order_needed {
            return None;
        }
        self.rev += 1;
        Some(SessionsChanged { rev: self.rev, changed, removed, order: order_needed.then(|| self.order.clone()), lists })
    }

    /// The whole list for a page connecting now. Whatever changed since the last message comes first, for
    /// the pages already connected (`Some`, to send to all before this).
    pub fn full(&mut self, list: &[SessionEntry]) -> (Option<SessionsChanged>, SessionsFull) {
        let before = self.diff(list);
        if !self.init {
            self.init = true;
            self.entries = list.iter().map(|e| (e.session_id.clone(), e.clone())).collect();
            self.order = list.iter().map(|e| e.session_id.clone()).collect();
        }
        let mut lists = SharedLists::default();
        let sessions = list.iter().map(|e| e.to_wire(&mut lists, |_| false)).collect();
        (before, SessionsFull { rev: self.rev, sessions, lists })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::{CommandInfo, HostToPage, Sessions};

    fn entry(id: &str, at: &str, commands: &[&str]) -> SessionEntry {
        let mut e: SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": id, "agent": "claude", "kind": "claude",
            "folder": { "path": "/f", "name": "f", "display": "/f", "branch": null },
            "title": id, "state": "idle", "updated_at": at
        }))
        .unwrap();
        e.commands = commands.iter().map(|c| CommandInfo { name: (*c).into(), description: format!("{c} does things"), hint: None }).collect();
        e
    }

    fn list(n: usize) -> Vec<SessionEntry> {
        (0..n).map(|i| entry(&format!("s{i:03}"), &format!("2026-11-27T10:{:02}:00Z", 59 - i), &["review", "compact", "init"])).collect()
    }

    /// The page: the whole list, then each change, through the frames as the socket carries them.
    struct Page {
        rev: u64,
        lists: SharedLists,
        list: Vec<SessionEntry>,
    }

    impl Page {
        fn connect(full: SessionsFull) -> Self {
            let f = match HostToPage::from_frame(&HostToPage::Sessions(full).to_frame()).unwrap() {
                HostToPage::Sessions(f) => f,
                _ => unreachable!(),
            };
            let mut list = f.sessions;
            for e in list.iter_mut() {
                e.hydrate(&f.lists);
            }
            Page { rev: f.rev, lists: f.lists, list }
        }

        fn take(&mut self, ch: SessionsChanged) -> usize {
            let frame = HostToPage::SessionsChanged(ch).to_frame();
            let HostToPage::SessionsChanged(ch) = HostToPage::from_frame(&frame).unwrap() else { unreachable!() };
            if ch.rev > self.rev {
                self.rev = ch.rev;
                wire::apply_changed(&mut self.list, &mut self.lists, ch);
            }
            frame.len()
        }
    }

    #[test]
    fn a_change_to_one_chat_sends_only_its_entry() {
        let mut host = list(40);
        let mut p = Published::default();
        let (none, full) = p.full(&host);
        assert!(none.is_none());
        let whole = HostToPage::Sessions(full.clone()).to_frame().len();
        let mut page = Page::connect(full);
        assert_eq!(page.list, host);
        // A rename of the 10th chat: one entry, in place, no order, no commands carried.
        host[9].name = Some("Renamed".into());
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.changed.len(), 1);
        assert_eq!(ch.changed[0].entry.session_id, host[9].session_id);
        assert_eq!(ch.changed[0].after.as_ref(), Some(&host[8].session_id));
        assert!(ch.order.is_none() && ch.removed.is_empty() && ch.lists.is_empty());
        assert!(ch.changed[0].entry.commands.is_empty() && ch.changed[0].entry.commands_ref.is_some());
        let sent = page.take(ch);
        assert!(sent * 20 < whole, "one change sent {sent} bytes, the whole list is {whole}");
        assert_eq!(page.list, host);
        // Nothing changed: nothing sent.
        assert!(p.diff(&host).is_none());
    }

    #[test]
    fn a_chat_moving_to_the_top_is_its_entry_alone() {
        let mut host = list(30);
        let mut p = Published::default();
        let mut page = Page::connect(p.full(&host).1);
        // touch: the 20th chat moves to the top with a new time.
        let mut e = host.remove(19);
        e.updated_at = "2026-11-27T11:00:00Z".into();
        host.insert(0, e);
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.changed.len(), 1);
        assert!(ch.changed[0].after.is_none());
        assert!(ch.order.is_none(), "a move needs no order");
        page.take(ch);
        assert_eq!(page.list, host);
    }

    #[test]
    fn a_chat_gone_is_said_by_its_id() {
        let mut host = list(10);
        let mut p = Published::default();
        let mut page = Page::connect(p.full(&host).1);
        let gone = host.remove(4);
        let ch = p.diff(&host).unwrap();
        assert!(ch.changed.is_empty());
        assert_eq!(ch.removed, vec![gone.session_id.clone()]);
        assert!(ch.order.is_none());
        page.take(ch);
        assert_eq!(page.list, host);
    }

    #[test]
    fn a_reordering_of_unchanged_chats_sends_the_order_only() {
        let mut host = list(8);
        let mut p = Published::default();
        let mut page = Page::connect(p.full(&host).1);
        // A sort by time that moves chats none of which changed (a quiet touch had made the list unsorted).
        host.swap(2, 5);
        let ch = p.diff(&host).unwrap();
        assert!(ch.changed.is_empty());
        assert!(ch.order.is_some());
        page.take(ch);
        assert_eq!(page.list, host);
    }

    #[test]
    fn each_command_list_is_sent_once() {
        let host = list(50);
        let mut p = Published::default();
        let (_, full) = p.full(&host);
        // 50 chats, one list: once.
        assert_eq!(full.lists.commands.len(), 1);
        let frame = HostToPage::Sessions(full.clone()).to_frame();
        assert_eq!(frame.matches("compact does things").count(), 1);
        let page = Page::connect(full);
        assert!(page.list.iter().all(|e| e.commands.len() == 3 && e.commands_ref.is_none()));
        assert_eq!(page.list, host);
    }

    #[test]
    fn a_new_command_list_goes_with_the_change_and_a_known_one_does_not() {
        let mut host = list(5);
        let mut p = Published::default();
        let mut page = Page::connect(p.full(&host).1);
        // Its agent announced another list: it goes with the entry.
        host[1].commands.push(CommandInfo { name: "new".into(), description: "new".into(), hint: None });
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.lists.commands.len(), 1);
        page.take(ch);
        assert_eq!(page.list, host);
        // Its state changes, its list does not: no list sent.
        host[1].state = wire::SessionState::Working;
        let ch = p.diff(&host).unwrap();
        assert!(ch.lists.is_empty());
        page.take(ch);
        assert_eq!(page.list, host);
        // Options: sent once, `Some(empty)` kept apart from `None`.
        host[2].config_options = Some(vec![]);
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.lists.options.len(), 1);
        page.take(ch);
        assert_eq!(page.list, host);
        assert_eq!(page.list[2].config_options, Some(vec![]));
        assert_eq!(page.list[3].config_options, None);
    }

    #[test]
    fn a_page_connecting_drops_changes_already_in_its_list() {
        let mut host = list(6);
        let mut p = Published::default();
        let mut a = Page::connect(p.full(&host).1);
        host[3].name = Some("x".into());
        // A change queued for the new page before its whole list (it subscribed first) is in the list.
        let queued = p.diff(&host).unwrap();
        host[4].name = Some("y".into());
        let (before, full) = p.full(&host);
        let mut b = Page::connect(full);
        b.take(queued.clone());
        b.take(before.clone().unwrap());
        assert_eq!(b.list, host);
        a.take(queued);
        a.take(before.unwrap());
        assert_eq!(a.list, host);
        let _ = Sessions { sessions: a.list };
    }

    #[test]
    fn a_chat_added_goes_where_the_list_has_it() {
        let mut host = list(6);
        let mut p = Published::default();
        let mut page = Page::connect(p.full(&host).1);
        // A fork right under its original, and a new chat at the top.
        host.insert(3, entry("fork", "2026-11-27T10:56:30Z", &["review"]));
        host.insert(0, entry("new", "2026-11-27T11:00:00Z", &[]));
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.changed.len(), 2);
        assert!(ch.order.is_none());
        page.take(ch);
        assert_eq!(page.list, host);
    }

    #[test]
    fn single_chat_rename_delta_stays_compact_and_deduplicates_command_lists() {
        // Tier 0 replacement for Playwright `listbytes` group: 60 chats sharing 2 large command
        // lists deduplicate those lists in `full()`, and renaming 1 chat sends only that entry's
        // compact delta frame (< 2 KB vs > 10 KB full list).
        let base_cmds: Vec<String> = (0..20).map(|i| format!("cmd{i:02}")).collect();
        let mut alt_cmds = base_cmds.clone();
        alt_cmds.push("extra".to_owned());
        let base_refs: Vec<&str> = base_cmds.iter().map(String::as_str).collect();
        let alt_refs: Vec<&str> = alt_cmds.iter().map(String::as_str).collect();

        let mut host: Vec<wire::SessionEntry> = (0..60)
            .map(|i| {
                let mut e = entry(
                    &format!("0b17e500-0000-4000-8000-{i:012x}"),
                    &format!("2026-12-15T10:{:02}:00Z", i),
                    if i % 2 == 0 { &base_refs } else { &alt_refs },
                );
                e.title = Some(format!("Bytes chat {i}"));
                e
            })
            .collect();

        let mut p = Published::default();
        let (_, full) = p.full(&host);
        assert_eq!(full.lists.commands.len(), 2, "60 chats with 2 distinct command sets must send only 2 lists");
        let full_bytes = wire::HostToPage::Sessions(full.clone()).to_frame().len();
        let mut page = Page::connect(full);

        host[17].name = Some("Renamed chat".into());
        let ch = p.diff(&host).unwrap();
        assert_eq!(ch.changed.len(), 1);
        assert_eq!(ch.changed[0].entry.session_id, host[17].session_id);
        assert!(ch.lists.is_empty(), "rename must not resend unchanged command lists");
        let delta_bytes = wire::HostToPage::SessionsChanged(ch.clone()).to_frame().len();
        assert!(
            delta_bytes < 2048 && full_bytes > delta_bytes * 5,
            "delta ({delta_bytes} B) must stay tiny compared to full list ({full_bytes} B)"
        );
        page.take(ch);
        assert_eq!(page.list[17].name.as_deref(), Some("Renamed chat"));
    }
}
