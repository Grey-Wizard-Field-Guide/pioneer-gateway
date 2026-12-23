//! What an agent reports about itself (standard core, group 2 — "The core decides from what the agent reports"): the
//! session capabilities its `initialize` answered (`agentCapabilities`: `loadSession`, and `sessionCapabilities`'
//! `fork`, `list`, `resume`), the latest per agent, kept by the guard ([`SlotGuard::reported`](super::SlotGuard::reported))
//! and, with `fork-from-report` on, in the state folder ([`FILE`]) so it holds from a restart on; the same for every agent.
//!
//! The behaviours that ask it, each behind its own development flag (rule 8): `fork-from-report` (whether a chat can be
//! forked, and the standard rule for opening the fork afterwards, [`then_load`]) and `recent-from-agent-list` (Recent
//! from an agent's own `session/list` where it has no reader of its own). With both off the record is kept and read
//! by nothing.

use agent_client_protocol_schema::v1::AgentCapabilities;
use agent_slots::{AgentDef, CANT_FORK};

/// What an agent reported at `initialize` about its sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reported {
    /// `sessionCapabilities.fork`: it forks a session (`session/fork`).
    pub fork: bool,
    /// `sessionCapabilities.list`: it lists its sessions (`session/list`).
    pub list: bool,
    /// `sessionCapabilities.resume`: it reopens a session without replay (`session/resume`).
    pub resume: bool,
    /// `loadSession`: it reopens a session with replay (`session/load`).
    pub load: bool,
}

impl Reported {
    pub fn of(caps: &AgentCapabilities) -> Self {
        let s = &caps.session_capabilities;
        Self { fork: s.fork.is_some(), list: s.list.is_some(), resume: s.resume.is_some(), load: caps.load_session }
    }
}

/// The file in the instance's state folder that keeps each agent's latest report (`fork-from-report` on only).
pub const FILE: &str = "agent-reports.json";

/// Keeps every agent's latest report at `path` (written whole, then moved into place).
pub fn save(path: &std::path::Path, all: &std::collections::BTreeMap<String, Reported>) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(all)?)?;
    std::fs::rename(&tmp, path)
}

/// The reports kept at `path`; none when there is no file or it can't be read.
pub fn load(path: &std::path::Path) -> std::collections::BTreeMap<String, Reported> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Whether a chat of `def` can be forked, and whether the fork is opened afterwards (`Some`), or that is decided at the
/// fork's own `initialize` (`None`: the standard rule, [`opens_after`]). Uses the agent's latest report (`latest`, the
/// one the page shows): no fork reported, refused; fork reported, [`then_load`]; nothing reported yet, its entry's
/// named exception, else decided at the fork's start (which is refused at `initialize` if the agent doesn't report fork).
pub fn fork_decision(def: &AgentDef, latest: Option<&Reported>) -> Result<Option<bool>, String> {
    match latest {
        Some(r) if !r.fork => Err(CANT_FORK.to_owned()),
        Some(r) => Ok(Some(then_load(def, r))),
        None => Ok(then_load_exception(def)),
    }
}

/// At the fork's `initialize`: open it afterwards as decided (`then_load`), else (`None`) the standard rule: when the
/// agent reports resume (`resumes`).
pub fn opens_after(then_load: Option<bool>, resumes: bool) -> bool {
    then_load.unwrap_or(resumes)
}

/// Whether a fork of `def`'s is opened afterwards (`then_load`): its entry's named exception where it has one (its fork
/// slot's `then_load`: Claude's and Codex's forks are open at once), else the
/// standard rule: opened afterwards when the agent reports `session/resume`.
pub fn then_load(def: &AgentDef, r: &Reported) -> bool {
    def.fork.as_ref().map(|f| f.then_load).unwrap_or(r.resume)
}

/// The entry's named exception for opening a fork afterwards, if it has one (`None`: the standard rule decides once the
/// agent has reported, [`then_load`]).
pub fn then_load_exception(def: &AgentDef) -> Option<bool> {
    def.fork.as_ref().map(|f| f.then_load)
}

/// Settings › Agents' "Fork a chat" line (and so the page's Fork) from what `def` last reported (`fork-from-report`): an
/// entry with a fork slot that reports fork keeps its line as before; one with none that reports fork is offered,
/// saying so; one that doesn't report fork is not offered. `None` (not reported yet): as before for an entry with a fork
/// slot; one with none says [`wire::devflags::FORK_NOT_REPORTED_YET`], distinct from a refusal.
pub fn fork_line(def: &AgentDef, r: Option<&Reported>, lines: &mut [wire::SlotLine]) {
    let Some(l) = lines.iter_mut().find(|l| l.slot == agent_slots::Slot::Fork.key() && l.fault.is_none()) else { return };
    // Not reported yet: an entry with a fork slot as before; one with none says it is known once it starts, not a refusal.
    let Some(r) = r else {
        if def.fork.is_none() {
            l.offered = false;
            l.says = wire::devflags::FORK_NOT_REPORTED_YET.into();
        }
        return;
    };
    match (r.fork, def.fork.is_some()) {
        (true, true) => {}
        (true, false) => {
            l.offered = true;
            l.says = if then_load(def, r) {
                "it reports session/fork over ACP; the fork is opened afterwards with session/resume, which it reports".into()
            } else {
                "it reports session/fork over ACP; the fork is open when it answers".into()
            };
        }
        (false, _) => {
            l.offered = false;
            l.says = format!("{CANT_FORK}: it doesn't report session/fork");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recorded `initialize` capability answers (`matrix.<agent>.capabilities`).
    const PROBE: &str = include_str!("../../tests/fixtures/initialize-probe.json");

    pub fn recorded() -> Vec<(String, Reported)> {
        let v: serde_json::Value = serde_json::from_str(PROBE).unwrap();
        v["agents"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, a)| (id.clone(), Reported::of(&serde_json::from_value::<AgentCapabilities>(a["agentCapabilities"].clone()).unwrap())))
            .collect()
    }

    fn def(id: &str) -> &'static AgentDef {
        crate::agent::AGENTS.iter().copied().find(|d| d.id == id).unwrap_or_else(|| panic!("no entry {id}"))
    }

    /// Not reported yet: an entry with a fork slot exactly as before; one with none (Antigravity) its own line, "known
    /// once it first starts", not the refusal words.
    fn assert_not_reported(d: &AgentDef, lines: &[wire::SlotLine], before: &[wire::SlotLine], id: &str) {
        if d.fork.is_some() {
            assert_eq!(lines, before, "{id}: not reported, as before");
            return;
        }
        let l = lines.iter().find(|l| l.slot == "fork").unwrap();
        let was = before.iter().find(|l| l.slot == "fork").unwrap();
        assert!(!l.offered && l.says == wire::devflags::FORK_NOT_REPORTED_YET, "{id}: {l:?}");
        assert!(was.says.contains(CANT_FORK) && l.says != was.says, "{id}: distinct from a refusal");
        assert_eq!(lines.iter().filter(|l| l.slot != "fork").collect::<Vec<_>>(), before.iter().filter(|l| l.slot != "fork").collect::<Vec<_>>());
    }

    /// Recent rows of an agent with no reader of its own, once it has listed over ACP: the page is told their source,
    /// its name and whether they can be brought in (so the row reads "folder · Antigravity · 18 h"); every agent with a
    /// reader of its own, or before it answers: as before.
    #[test]
    fn listed_rows_say_whose_they_are() {
        let listed = crate::agent::acp::Listed { rows: vec![], loads: true };
        let on = crate::agent::SlotGuard::new();
        for (id, _) in recorded() {
            let d = def(&id);
            let today = crate::agent::sessions(d);
            let mut b = today.clone();
            on.sessions_info(d, &mut b);
            assert_eq!(b, today, "{id}: before it answers, as before");
            on.listed(d, Ok(Some(listed.clone())));
            on.sessions_info(d, &mut b);
            if id == "antigravity" {
                let rows = crate::agent::acp::rows(d, &crate::agent::acp::Listed { rows: vec![crate::agent::acp::Row { id: "s".into(), cwd: "/".into(), title: None, updated: None }], loads: true }, vec![]);
                assert_eq!(b, Some(wire::SessionsInfo { source: rows[0].source.into(), label: "Antigravity".into(), bring_in: true }), "{id}");
            } else {
                assert_eq!(b, today, "{id}: its own reader's, as before");
            }
        }
    }

    #[test]
    fn the_recorded_answers_read_alike_for_every_agent() {
        let r: std::collections::BTreeMap<_, _> = recorded().into_iter().collect();
        assert_eq!(r["antigravity"], Reported { fork: true, list: true, resume: true, load: true });
        assert_eq!(r["claude"], Reported { fork: true, list: true, resume: true, load: true });
        assert_eq!(r["codex"], Reported { fork: true, list: true, resume: true, load: true });
        assert_eq!(r["harness/builder"], Reported { fork: true, list: false, resume: false, load: true });
    }

    /// Opening a fork afterwards: Claude, Codex and our harness by their named exception, as before; Antigravity (no
    /// exception) by the standard rule, from its report of resume.
    #[test]
    fn then_load_is_the_exception_else_the_standard_rule() {
        for (id, r) in recorded() {
            let d = def(&id);
            match d.fork.as_ref() {
                Some(f) => assert_eq!(then_load(d, &r), f.then_load, "{id}: its exception, as before"),
                None => assert_eq!(then_load(d, &r), r.resume, "{id}: the standard rule"),
            }
        }
        assert!(then_load(def("antigravity"), &Reported { resume: true, ..Default::default() }));
        assert!(!then_load(def("antigravity"), &Reported { resume: false, ..Default::default() }));
        assert_eq!(then_load_exception(def("antigravity")), None);
    }

    /// The Fork line from the recorded answers: Antigravity offered; Claude, Codex and our harness exactly as before;
    /// nothing reported: as before for every agent; an agent that doesn't report fork: not offered.
    #[test]
    fn fork_line_from_the_recorded_answers() {
        for (id, r) in recorded() {
            let d = def(&id);
            let before = agent_slots::contract(d);
            let fork_before = before.iter().find(|l| l.slot == "fork").unwrap().clone();
            let mut lines = before.clone();
            fork_line(d, None, &mut lines);
            assert_not_reported(d, &lines, &before, &id);
            fork_line(d, Some(&r), &mut lines);
            let fork = lines.iter().find(|l| l.slot == "fork").unwrap();
            if id == "antigravity" {
                assert!(!fork_before.offered && fork.offered, "{id}: offered from its report: {fork:?}");
            } else {
                assert_eq!(fork, &fork_before, "{id}: the same Fork answer as before");
            }
            assert_eq!(lines.iter().filter(|l| l.slot != "fork").collect::<Vec<_>>(), before.iter().filter(|l| l.slot != "fork").collect::<Vec<_>>(), "{id}: only Fork");
            let mut lines = before.clone();
            fork_line(d, Some(&Reported { fork: false, ..r }), &mut lines);
            assert!(!lines.iter().find(|l| l.slot == "fork").unwrap().offered, "{id}: not reported fork, not offered");
        }
    }

    /// Every agent having reported as recorded: Antigravity offered Fork; Claude, Codex and our
    /// harness keep their Fork answer; Antigravity's Rewind stays unoffered.
    #[test]
    fn fork_from_report_offers_antigravity_only_new() {
        let on = crate::agent::SlotGuard::new();
        for (id, r) in recorded() {
            let d = def(&id);
            let before = agent_slots::contract(d);
            let mut lines = before.clone();
            on.fork_line(d, &mut lines);
            assert_not_reported(d, &lines, &before, &id);
            on.reported(d, r);
            let mut b = before.clone();
            on.fork_line(d, &mut b);
            let fork = |l: &[wire::SlotLine]| l.iter().find(|l| l.slot == "fork").map(|l| (l.offered, l.says.clone())).unwrap();
            let rewind = |l: &[wire::SlotLine]| l.iter().find(|l| l.slot == "rewind").map(|l| (l.offered, l.says.clone())).unwrap();
            if id == "antigravity" {
                assert!(!fork(&before).0 && fork(&b).0, "{id}: offered Fork from its report");
                assert!(!rewind(&b).0, "{id}: no Rewind (its named exception)");
            } else {
                assert_eq!(fork(&before), fork(&b), "{id}: the same Fork answer as before");
            }
            assert_eq!(rewind(&before), rewind(&b), "{id}: Rewind unchanged");
        }
    }

    /// ACP-first listing: every outside agent that answers `session/list` lists from ACP; before it answers or
    /// when it does not offer `session/list`, its file reader answers.
    #[test]
    fn acp_listing_uses_session_list_when_offered() {
        let on = crate::agent::SlotGuard::new();
        let listed = crate::agent::acp::Listed { rows: vec![], loads: true };
        for (id, r) in recorded() {
            let d = def(&id);
            assert!(on.list_due(d, true), "{id}: due at start");
            on.listed(d, Ok(r.list.then(|| listed.clone())));
            let from = on.first(d, || "files", |_, _| "acp");
            assert_eq!(from, if r.list { "acp" } else { "files" }, "{id}");
            assert_eq!(crate::agent::brings_in(&on, d), if r.list { true } else { d.sessions.as_ref().is_some_and(|s| s.bring_in) }, "{id}");
        }
    }

    /// The decision inside `fork()`: from the agent's latest report.
    #[test]
    fn fork_decision_cases() {
        let (ag, cl) = (def("antigravity"), def("claude"));
        let full = Reported { fork: true, list: true, resume: true, load: true };
        // Nothing reported yet: the exception where it has one, else decided at the fork's start.
        assert_eq!(fork_decision(ag, None), Ok(None));
        assert_eq!(fork_decision(cl, None), Ok(Some(cl.fork.as_ref().unwrap().then_load)));
        // Reports fork but not resume: not opened afterwards (no exception); Claude keeps its exception.
        let no_resume = Reported { resume: false, ..full };
        assert_eq!(fork_decision(ag, Some(&no_resume)), Ok(Some(false)));
        assert_eq!(fork_decision(cl, Some(&no_resume)), Ok(Some(cl.fork.as_ref().unwrap().then_load)));
        assert_eq!(fork_decision(ag, Some(&full)), Ok(Some(true)));
        // Reports no fork: refused, for every agent alike.
        for (id, r) in recorded() {
            assert_eq!(fork_decision(def(&id), Some(&Reported { fork: false, ..r })), Err(CANT_FORK.to_owned()), "{id}");
        }
        // The fallback at the fork's initialize.
        assert!(opens_after(None, true) && !opens_after(None, false));
        assert!(opens_after(Some(true), false) && !opens_after(Some(false), true));
    }

    /// The kept file round-trips, and restores into a guard after a restart (the page right from the start).
    #[test]
    fn persisted_report_round_trips() {
        let dir = std::env::temp_dir().join(format!("agent-reports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        assert!(load(&path).is_empty(), "no file: none");
        let g = crate::agent::SlotGuard::new();
        for (id, r) in recorded() {
            g.reported(def(&id), r);
        }
        save(&path, &g.reports()).unwrap();
        let kept = load(&path);
        assert_eq!(kept, g.reports());
        let after = crate::agent::SlotGuard::new();
        assert_eq!(after.report_of(def("antigravity")), None);
        after.restore_reports(kept);
        assert_eq!(after.reports(), g.reports());
        assert_eq!(fork_decision(def("antigravity"), after.report_of(def("antigravity")).as_ref()), Ok(Some(true)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- The standard core: an agent with no reader of its own files ----

    /// With an exception off (an agent with no reader of its own files), no chat is ever loaded just to read it: the
    /// Gateway's ways of reading a chat that is not running (bringing it in, its history) never start or load it. Only a
    /// person's start, prompt or mail does.
    #[test]
    fn reading_a_chat_never_loads_it() {
        let src = include_str!("../server.rs");
        let body = |start: &str| {
            let i = src.find(start).unwrap_or_else(|| panic!("server.rs: {start}"));
            let rest = &src[i + start.len()..];
            let end = rest.find("\n    pub ").into_iter().chain(rest.find("\n    fn ")).chain(rest.find("\n    async fn ")).min().unwrap();
            &rest[..end]
        };
        for f in ["pub async fn bring_in(", "pub async fn sync_mirror(", "fn sync_mirror_blocking(", "pub async fn import_outside_sessions("] {
            let b = body(f);
            for starts in ["ensure_running", "start_existing", "AgentConnection::start", "session/load", "acp::replay"] {
                assert!(!b.contains(starts), "{f} {starts}: reading a chat would load it");
            }
        }
    }

    /// The mode a reopened chat is sent: a chosen mode is set back on its own, a new chat takes the start mode, and a
    /// reopened chat takes its agent's saved mode where its entry reads it.
    #[test]
    fn the_mode_sent_respects_chosen_new_and_saved_mode() {
        use crate::agents::mode_to_send;
        use agent_slots::Saved;
        let owners = || Some("full-access".to_owned());
        assert_eq!(mode_to_send(true, false, true, Some(Saved::Mode("m".into())), owners, "s"), None);
        assert_eq!(mode_to_send(false, true, false, None, owners, "s"), owners());
        assert_eq!(mode_to_send(false, false, false, None, owners, "s"), None);
        assert_eq!(mode_to_send(false, false, true, Some(Saved::Mode("m".into())), owners, "s").as_deref(), Some("m"));
        assert_eq!(mode_to_send(false, false, true, Some(Saved::None), owners, "s"), owners());
        assert_eq!(mode_to_send(false, false, true, Some(Saved::Unmatched("x".into())), owners, "s"), None);
        assert_eq!(mode_to_send(false, false, true, None, owners, "s"), None);
    }
}

