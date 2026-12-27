//! Pioneer's permission overrides on the page (`pioneer-permission-overrides`, `accept-all-in-this-chat`):
//! what the host last sent, how a page changes it, the card's line of
//! agent boxes, and the accept-all line in a chat. The agents are always the Editor's list at the moment (the registry's
//! entries, by id and label); none is named here.

use dioxus::prelude::*;
use wire::{
    AgentId,
    perms::{Mask, Permissions, PermissionsOp},
};

/// Pioneer's overrides and the way to change them, provided by the page's root.
#[derive(Clone, Copy)]
pub struct PermsCtx {
    pub state: ReadSignal<Permissions>,
    pub send: Callback<PermissionsOp>,
    /// The agent Settings › Agents should bring into view and mark (a card's "turn on"); cleared once shown.
    pub focus: Signal<Option<AgentId>>,
}

/// The rules an Always allow saves from a card judged by risk: for each part it saves one for, the chip picked
/// (`picks`, an index into its chips; a disabled or missing one keeps its default).
pub fn picked_rules(card: &wire::perms::RiskCard, picks: &[usize]) -> Vec<Option<wire::Scope>> {
    card.to_save()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let at = picks.get(i).copied().unwrap_or(p.chosen);
            p.chips.get(at).filter(|c| !c.disabled).or_else(|| p.chips.iter().find(|c| !c.disabled)).map(|c| c.scope.clone())
        })
        .collect()
}

/// Whether accept-all is on in `chat` (subscribes).
pub fn accepting_all(chat: &str) -> bool {
    try_consume_context::<PermsCtx>().is_some_and(|c| c.state.read().accepting_all(chat))
}

/// The chats whose accept-all went on (`true`) or off (`false`) between two states the host sent.
pub fn accept_all_changes(before: &Permissions, after: &Permissions) -> Vec<(String, bool)> {
    let on = after.accept_all.iter().filter(|c| !before.accept_all.contains(c)).map(|c| (c.clone(), true));
    let off = before.accept_all.iter().filter(|c| !after.accept_all.contains(c)).map(|c| (c.clone(), false));
    on.chain(off).collect()
}

/// The line marked in the chat when accept-all goes on or off.
pub fn accept_all_line(on: bool) -> String {
    let d = js_now_hm();
    format!("Accept all in this chat · {} · {d}", if on { "on" } else { "off" })
}

#[cfg(target_arch = "wasm32")]
fn js_now_hm() -> String {
    let d = js_sys::Date::new_0();
    format!("{}:{:02}", d.get_hours(), d.get_minutes())
}

#[cfg(not(target_arch = "wasm32"))]
fn js_now_hm() -> String {
    String::new()
}

/// The card's line of boxes: one per agent of the list (its id and label), this chat's agent first and ticked
/// ("just this agent"), then "all agents".
pub fn card_agents(list: &[(AgentId, String)], this: &AgentId) -> Vec<(AgentId, String, bool)> {
    let mut out: Vec<(AgentId, String, bool)> = list.iter().filter(|(id, _)| id == this).map(|(id, l)| (id.clone(), l.clone(), true)).collect();
    if out.is_empty() {
        let short = this.0.rsplit('/').next().unwrap_or(&this.0).to_owned();
        out.push((this.clone(), short, true));
    }
    out.extend(list.iter().filter(|(id, _)| id != this).map(|(id, l)| (id.clone(), l.clone(), false)));
    out
}

/// A box clicked on the card's line: an agent's (`Some`), or "all agents" (`None`). "Just this agent" can be unticked
/// only when another agent or "all agents" is ticked, so an Always allow always covers someone.
pub fn toggle(mask: &Mask, agent: Option<&AgentId>, this: &AgentId) -> Mask {
    let mut m = mask.clone();
    match agent {
        None => m.all = !m.all,
        Some(a) if m.agents.contains(a) => m.agents.retain(|x| x != a),
        Some(a) => m.agents.push(a.clone()),
    }
    if !m.all && m.agents.is_empty() {
        m.agents.push(this.clone());
    }
    m
}

#[cfg(test)]
mod tests {
    /// The overrides pieces never build page script from data (an agent's id with `'` or `\` must stay data): the
    /// Agents row scrolls through Dioxus's MountedData.
    #[test]
    fn no_script_is_built_from_an_agents_id() {
        // e.g. an id like harness/x');alert(1)// must never reach a script.
        for src in [include_str!("components/settings.rs"), include_str!("components/tool_card.rs"), include_str!("perms.rs")] {
            assert!(!src.contains(concat!("eval(&", "format!")), "a script built from data");
        }
    }

    use super::*;

    fn a(s: &str) -> AgentId {
        AgentId(s.into())
    }

    #[test]
    fn the_cards_boxes_come_from_the_list_this_agent_first_and_ticked() {
        let list = vec![(a("x/one"), "one".to_owned()), (a("two"), "two".to_owned()), (a("three"), "three".to_owned())];
        let got = card_agents(&list, &a("two"));
        assert_eq!(got.iter().map(|(i, _, t)| (i.0.as_str(), *t)).collect::<Vec<_>>(), [("two", true), ("x/one", false), ("three", false)]);
        // An agent added to the list later gets its box with no change here.
        let mut more = list.clone();
        more.push((a("added-later"), "added".to_owned()));
        assert_eq!(card_agents(&more, &a("two")).len(), 4);
        // This chat's agent no longer in the list: its box still first.
        assert_eq!(card_agents(&list, &a("gone"))[0], (a("gone"), "gone".to_owned(), true));
    }

    #[test]
    fn ticking_one_some_all() {
        let me = a("me");
        let m = Mask::just(&me);
        let m2 = toggle(&m, Some(&a("other")), &me);
        assert_eq!(m2.agents, vec![me.clone(), a("other")]);
        let m3 = toggle(&m2, Some(&me), &me);
        assert_eq!(m3.agents, vec![a("other")]);
        // The last one ticked stays ticked.
        assert_eq!(toggle(&Mask::just(&me), Some(&me), &me), Mask::just(&me));
        let all = toggle(&m, None, &me);
        assert!(all.all);
        assert!(!toggle(&all, None, &me).all);
    }

    /// Settings lists unified Permissions and omits retired legacy Approvals (keeping `Section::Approvals`
    /// only for the backwards-compatible redirect to `Section::Permissions`).
    #[test]
    fn settings_lists_permissions_without_legacy_approvals() {
        use crate::model::Section;
        let listed: Vec<Section> = Section::listed().collect();
        assert_eq!(listed.len(), Section::ALL.len() - 1);
        assert!(listed.contains(&Section::Permissions));
        assert!(listed.contains(&Section::Prototypes));
        assert!(!listed.contains(&Section::Approvals));
        assert_eq!(Section::from_id("approvals"), Some(Section::Approvals));
    }

    #[test]
    fn accept_all_lines_follow_the_changes() {
        let before = Permissions { accept_all: vec!["a".into(), "b".into()], ..Default::default() };
        let after = Permissions { accept_all: vec!["b".into(), "c".into()], ..Default::default() };
        assert_eq!(accept_all_changes(&before, &after), vec![("c".to_owned(), true), ("a".to_owned(), false)]);
        assert!(accept_all_changes(&after, &after).is_empty());
    }
}
