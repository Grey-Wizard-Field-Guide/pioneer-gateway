//! The one seam of `agent-slots-guarded` (rule 8; step 4 of "Agent readers: the existing slots made general", Plugin
//! principles 3; audit, 1): every call the Gateway makes into an agent's slots goes through [`SlotGuard::call`]. Off,
//! the slot is called as before, on the caller's thread. On, it runs on a thread of its own with its panic caught and
//! its slot's limit (`agent_slots::guard`); a fault marks that slot of that agent "faulty" in Settings › Agents with the
//! reason, and the caller answers as it does when the agent has nothing to give, so only that extra stops. A call that
//! ran out of time is not called again until it has answered; a later answer in time clears the mark.
//!
//! The guard, not the agent's reader, fails closed for Running elsewhere (`machine::live`); a scan that fails drops that
//! agent's cache (`machine::scan_one`). The guard is a declared resource: built with the registry from the flags, and
//! handed to whatever calls a slot (the registry, Recent's index, the mirror, the features in `agent/mod.rs`).
//!
//! Step 5 (`agent-slots-general`, rule 8): [`SlotGuard::shaped`] is the one place that flag chooses today's reader or
//! the answer-shaped slot; every slot call that has both goes through it. The reshaped readers run guarded from their
//! first day, so the flag turns the guard on with it; a history stream is followed through [`SlotGuard::follow`], each
//! item bounded by its slot's limit and a quiet stream closed at [`Slot::IDLE`]; a reader that steps aside on a format
//! it does not know marks its slot's line with what paused.
//!
//! Step 6 (`agent-slots-branches`, rule 8): [`SlotGuard::home`] is the one place that flag chooses what home a reader
//! is handed: the whole home, as before, or only its agent's own folder (`Home::only`; Plugin principles 3, audit 4).
//! Every slot call that hands a reader a home goes through it. On, it brings the guard with it.
//!
//! Step 7: [`SlotGuard::sign_in`] is the one place an agent's sign-in comes from: what the agent last answered over ACP
//! ([`SlotGuard::heard`]: a start or prompt answered "Authentication required", a start that opened, and the sign-in
//! methods its `initialize` named), never its login file (AH-H14's check, deleted). Every read of a sign-in goes
//! through it. It needs no guarding: no agent code is called for it.
//!
//! Step 8 (`agent-acp-first`, rule 8): [`SlotGuard::first`] is the one place that flag chooses between what an agent
//! answered over ACP (its `session/list`, kept here by [`SlotGuard::listed`]) and its file reader: Recent's rows and
//! whether a conversation of it can be brought in. Off, or before the agent has answered, or for an agent that doesn't
//! offer `session/list`: its file reader, as before. On its own it brings no guard.
//!
//! One index per conversation file (`agent-file-index`, rule 8): which [`agent_slots::index::FileIndex`] the readers are
//! handed, in the home [`SlotGuard::home`] gives them, is the one seam: the pass-through, as before, or the store
//! (`agent::index::Store`), built with the guard (one per instance, under its state folder) and kept by it. A fold that
//! fails marks its agent's line in Settings › Agents. On, it brings the guard with it.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use agent_slots::{
    AgentDef, Slot,
    guard::{self, End, Fault, Followed},
    history::Stream,
};

pub struct SlotGuard {
    /// What each agent last answered over ACP about its sign-in, by its entry's id (step 7).
    heard: Mutex<HashMap<&'static str, Heard>>,
    /// What each agent last listed over ACP, by its entry's id, and when it was asked (step 8).
    lists: Mutex<HashMap<&'static str, Asked>>,
    /// Counts each answer that changed what an agent lists, so Recent's index reads again.
    lists_seen: std::sync::atomic::AtomicU64,
    /// Calls that ran out of time and have not ended yet, by (agent kind, slot).
    late: Late,
    /// The slots that are faulty now, by (agent kind, slot key): why, in words.
    faults: Mutex<BTreeMap<(&'static str, &'static str), String>>,
    /// Told each time the faults change, so the pages are sent the registry again.
    changed: tokio::sync::watch::Sender<u64>,
    /// The file-index store handed to readers (under `<state>/file-index/` in production, in-memory in tests).
    store: Arc<super::index::Store>,
    /// What the readers are handed (backed by `store`).
    index: agent_slots::index::Index,
    /// What each agent last reported at `initialize` (the standard core, group 2: `agent::report`), by its entry's id;
    /// kept in the state folder (`agent::report::FILE`).
    reported_by: Mutex<HashMap<&'static str, super::report::Reported>>,
}

impl Default for SlotGuard {
    fn default() -> Self {
        Self::build(None)
    }
}

impl std::fmt::Debug for SlotGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotGuard").finish_non_exhaustive()
    }
}

/// What an agent last answered over ACP about its sign-in (step 7).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Heard {
    /// A start opened (`true`), or a start or a prompt was answered "Authentication required" (`false`).
    pub signed_in: bool,
    /// The names of the sign-in methods its `initialize` named (ACP's `authMethods`), the last it named any.
    pub methods: Vec<String>,
}

/// One ask of an agent's `session/list` (step 8): its answer (`None`: it doesn't offer it, or not answered yet), when
/// it was asked, and whether an ask is going on.
#[derive(Debug, Clone)]
struct Asked {
    listed: Option<crate::agent::acp::Listed>,
    at: std::time::Instant,
    going: bool,
}

/// One call's state, shared by the caller and the call's thread: whether it has ended, and whether the caller gave up
/// on it.
#[derive(Default)]
struct Call {
    done: bool,
    late: bool,
}

/// Calls that ran out of time, by (agent kind, slot).
type Late = Arc<Mutex<HashMap<(&'static str, Slot), u32>>>;

/// However a call ends (an answer, a panic, or its stream dropped), a call the caller gave up on stops holding its slot.
struct Ends(Arc<Mutex<Call>>, Late, (&'static str, Slot));

impl Drop for Ends {
    fn drop(&mut self) {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        c.done = true;
        if c.late {
            let mut l = self.1.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(n) = l.get_mut(&self.2) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

/// A stream that holds its call until it is dropped.
struct Held(Stream, #[allow(dead_code)] Ends);

impl Iterator for Held {
    type Item = agent_slots::history::Next;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }
}

impl SlotGuard {
    fn build(store: Option<Arc<super::index::Store>>) -> Self {
        let store = store.unwrap_or_else(|| super::index::Store::new(None));
        let index = agent_slots::index::Index::of(store.clone());
        let changed = tokio::sync::watch::channel(0).0;
        // A fold that fails, or a failed file folded again, changes Settings › Agents: the pages are told.
        let told = changed.clone();
        store.on_fault(move || told.send_modify(|n| *n += 1));
        Self {
            heard: Mutex::default(),
            lists: Mutex::default(),
            lists_seen: std::sync::atomic::AtomicU64::new(0),
            late: Late::default(),
            faults: Mutex::default(),
            changed,
            store,
            index,
            reported_by: Mutex::default(),
        }
    }

    /// Guarded slots backed by an in-memory file index.
    pub fn new() -> Arc<Self> {
        Self::new_with(None)
    }

    /// Guarded slots handing readers `store` (the instance's own under its state folder),
    /// or one kept in memory only when none is given.
    pub fn new_with(store: Option<Arc<super::index::Store>>) -> Arc<Self> {
        Arc::new(Self::build(store))
    }

    /// The store the readers are handed, to share with another guard of the same instance.
    pub fn store(&self) -> Arc<super::index::Store> {
        self.store.clone()
    }

    /// Recent from what `def` answered over ACP (its `session/list`, kept here by [`SlotGuard::listed`])
    /// once it has answered, else `files` (its file reader). Recent's rows and whether a conversation
    /// can be brought in choose here, and nowhere else.
    pub fn first<T, F: FnOnce() -> T>(&self, def: &AgentDef, files: F, acp: impl FnOnce(&crate::agent::acp::Listed, F) -> T) -> T {
        let listed = self.lists.lock().unwrap().get(def.id).and_then(|a| a.listed.clone());
        match listed {
            Some(l) => acp(&l, files),
            None => files(),
        }
    }

    /// Whether Recent lists `def`'s past conversations from what it lists over ACP, and whether one
    /// of them can be opened and continued here (it loads one): `None` before it has answered a list
    /// (or when it doesn't offer `session/list`, so its file reader lists them). Settings › Agents' words read it.
    pub fn lists_over_acp(&self, def: &AgentDef) -> Option<bool> {
        self.lists.lock().unwrap().get(def.id).and_then(|a| a.listed.as_ref()).map(|l| l.loads)
    }

    /// Settings › Agents' "Past conversations" line as Recent has them: offered, from what `def`
    /// itself lists over ACP, once it has answered a `session/list` ([`Self::lists_over_acp`]: its own answer, never its
    /// name). Before it has answered (or when it doesn't offer `session/list`), the line as before.
    pub fn sessions_line(&self, def: &AgentDef, lines: &mut [wire::SlotLine]) {
        let Some(loads) = self.lists_over_acp(def) else { return };
        if let Some(l) = lines.iter_mut().find(|l| l.slot == Slot::Sessions.key()) {
            l.offered = true;
            l.says = if loads {
                "the chats it itself lists over ACP (its session/list) from the folder it runs on; one can be continued here".into()
            } else {
                "the chats it itself lists over ACP (its session/list) from the folder it runs on, read-only".into()
            };
        }
    }

    /// The page's "Past conversations" source for an agent with no reader of its own once it has listed over ACP:
    /// its rows' source key, its name, and whether one can be brought in, as `acp::rows` gives them, so its Recent
    /// rows say whose they are and Start/Open… bring them in. An agent with a reader of its own, or before it has
    /// answered: as before.
    pub fn sessions_info(&self, def: &AgentDef, info: &mut Option<wire::SessionsInfo>) {
        if info.is_some() || def.sessions.is_some() {
            return;
        }
        if let Some(loads) = self.lists_over_acp(def) {
            *info = Some(wire::SessionsInfo { source: def.id.into(), label: def.look.name.into(), bring_in: loads });
        }
    }

    /// Whether `def` is due to be asked for its list (step 8): no ask of it going on, and never asked or
    /// last asked [`acp::EVERY`](crate::agent::acp::EVERY) ago (`now`: at the Gateway's start, whenever it was). Marks
    /// the ask as going when it is.
    pub fn list_due(&self, def: &AgentDef, now: bool) -> bool {
        let mut all = self.lists.lock().unwrap();
        let due = all.get(def.id).is_none_or(|a| !a.going && (now || a.at.elapsed() >= crate::agent::acp::EVERY));
        if due {
            let listed = all.get(def.id).and_then(|a| a.listed.clone());
            all.insert(def.id, Asked { listed, at: std::time::Instant::now(), going: true });
        }
        due
    }

    /// Told what `def` listed over ACP (step 8): `Ok(Some)` its list, `Ok(None)` it doesn't offer `session/list` (its
    /// file reader answers), `Err` the ask failed (what it listed before is kept). Whether what it lists changed.
    pub fn listed(&self, def: &AgentDef, answer: Result<Option<crate::agent::acp::Listed>, String>) -> bool {
        let mut all = self.lists.lock().unwrap();
        let before = all.get(def.id).and_then(|a| a.listed.clone());
        let now = match answer {
            Ok(l) => l,
            Err(_) => before.clone(),
        };
        let changed = now != before;
        all.insert(def.id, Asked { listed: now, at: std::time::Instant::now(), going: false });
        if changed {
            self.lists_seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        changed
    }

    /// Counts each change in what the agents list over ACP (step 8; always 0 with the flag off).
    pub fn lists_seen(&self) -> u64 {
        self.lists_seen.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Told what an agent reported at `initialize` (the standard core, group 2), kept as its agent's latest. Whether it
    /// changed (Settings › Agents' lines may then change, and the kept file is written again).
    pub fn reported(&self, def: &AgentDef, r: super::report::Reported) -> bool {
        self.reported_by.lock().unwrap().insert(def.id, r) != Some(r)
    }

    /// Every agent's latest report, by its entry's id (what the state folder keeps).
    pub fn reports(&self) -> std::collections::BTreeMap<String, super::report::Reported> {
        self.reported_by.lock().unwrap().iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    /// The reports kept from before a restart (`agent::report::load`), for the agents this build has an entry for.
    pub fn restore_reports(&self, kept: std::collections::BTreeMap<String, super::report::Reported>) {
        let mut all = self.reported_by.lock().unwrap();
        for d in crate::agent::AGENTS.iter() {
            if let Some(r) = kept.get(d.id) {
                all.entry(d.id).or_insert(*r);
            }
        }
    }

    /// What `def` last reported at `initialize`, in any chat.
    pub fn report_of(&self, def: &AgentDef) -> Option<super::report::Reported> {
        self.reported_by.lock().unwrap().get(def.id).copied()
    }

    /// Settings › Agents' "Fork a chat" line, the page's Fork, from what `def` last reported (`agent::report::fork_line`).
    pub fn fork_line(&self, def: &AgentDef, lines: &mut [wire::SlotLine]) {
        super::report::fork_line(def, self.report_of(def).as_ref(), lines);
    }

    /// `def`'s sign-in as it last answered over ACP (step 7; `None`: it hasn't answered yet, or has nothing to sign in
    /// to): what the login is and its own command to sign in, as its entry declares them; an entry that declares none:
    /// the sign-in methods it named, in general words. Its files are never read for it; every read of an agent's
    /// sign-in comes here, and nowhere else.
    pub fn sign_in(&self, def: &AgentDef) -> Option<agent_slots::types::SignIn> {
        let h = self.heard.lock().unwrap().get(def.id).cloned()?;
        let (what, how) = match def.signs_in {
            Some(s) => (s.what.to_owned(), s.how.to_owned()),
            None if !h.methods.is_empty() => (h.methods.join(" or "), format!("{} (sign in as it says)", def.label)),
            None => ("its login".to_owned(), format!("{} (sign in as it says)", def.label)),
        };
        Some(agent_slots::types::SignIn { signed_in: h.signed_in, what, how })
    }

    /// The sign-in methods `def` last named over ACP (its `initialize`'s `authMethods`).
    pub fn methods(&self, def: &AgentDef) -> Vec<String> {
        self.heard.lock().unwrap().get(def.id).map(|h| h.methods.clone()).unwrap_or_default()
    }

    /// Told what `def` answered over ACP about its sign-in (step 7): `signed_in`, and the names of the sign-in
    /// methods its `initialize` named (none: the ones it named before are kept). Whether what it shows changed.
    pub fn heard(&self, def: &AgentDef, signed_in: bool, methods: Vec<String>) -> bool {
        let mut all = self.heard.lock().unwrap();
        let before = all.get(def.id).cloned();
        let methods = if methods.is_empty() { before.as_ref().map(|b| b.methods.clone()).unwrap_or_default() } else { methods };
        let now = Heard { signed_in, methods };
        let changed = before.as_ref() != Some(&now);
        all.insert(def.id, now);
        changed
    }

    /// The home `def`'s reader is handed: only its own folder (or the checkout it runs from), never another agent's
    /// or the rest of `$HOME` (`Home::only`), carrying the shared file-index store.
    pub fn home(&self, def: &AgentDef, home: &agent_slots::Home) -> agent_slots::Home {
        home.only(def).with_index(self.index.clone())
    }

    /// A history stream of `def`'s `slot`, followed through the guard (step 5; audit, 1): on a thread of its own, its
    /// panic caught, each item bounded by the slot's limit and a stream quiet past [`Slot::IDLE`] once caught up closed
    /// (not a fault). A fault marks the slot as [`Self::call`] does; a step aside marks it with what paused; an answer
    /// clears the mark. A stream whose item ran out of time holds its slot until it ends.
    pub fn follow(&self, def: &AgentDef, slot: Slot, open: impl FnOnce() -> Stream + Send + 'static) -> Followed {
        let key = (def.kind.key(), slot);
        if self.late.lock().unwrap().get(&key).is_some_and(|n| *n > 0) {
            if self.fault(def, slot).is_none() {
                self.mark(key, Some(Fault::Busy.to_string()));
            }
            return Followed { lines: Vec::new(), end: End::Fault(Fault::Busy) };
        }
        let call = Arc::new(Mutex::new(Call::default()));
        let (c, late) = (call.clone(), self.late.clone());
        let out = guard::follow(slot.limit(), Slot::IDLE, move || {
            let ends = Ends(c, late, key);
            Box::new(Held(open(), ends)) as Stream
        });
        match &out.end {
            End::Caught(_) | End::Idle(_) | End::Ended => self.mark(key, None),
            End::Aside(why) => {
                eprintln!("agents: {} {}: stepped aside: {why}", def.id, slot.key());
                self.mark(key, Some(format!("its record is in a shape this reader doesn't know ({why}), so reading it paused")));
            }
            End::Fault(f) => {
                if let Fault::TimedOut(_) = f {
                    let mut c = call.lock().unwrap();
                    if !c.done {
                        c.late = true;
                        *self.late.lock().unwrap().entry(key).or_default() += 1;
                    }
                }
                eprintln!("agents: {} {}: faulty: {f}", def.id, slot.key());
                self.mark(key, Some(f.to_string()));
            }
        }
        out
    }

    /// Told each time a slot becomes faulty or answers again.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Call `f`, a call into `def`'s `slot`, guarded: on a thread of its own, its panic caught, bounded by its slot's
    /// limit; `Err` is the fault, already marked.
    pub fn call<T: Send + 'static>(&self, def: &AgentDef, slot: Slot, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Fault> {
        self.guarded(def, slot, f)
    }

    /// Guarded slot execution: on a thread of its own, its panic caught, bounded by its slot's limit; a fault marks
    /// that slot of that agent faulty (shown on its line in Settings › Agents) and is `Err`. A call past its limit is
    /// not made again until it has ended.
    pub fn guarded<T: Send + 'static>(&self, def: &AgentDef, slot: Slot, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Fault> {
        let key = (def.kind.key(), slot);
        if self.late.lock().unwrap().get(&key).is_some_and(|n| *n > 0) {
            // Still faulty: the late call's own reason stays on the line.
            if self.fault(def, slot).is_none() {
                self.mark(key, Some(Fault::Busy.to_string()));
            }
            return Err(Fault::Busy);
        }
        let call = Arc::new(Mutex::new(Call::default()));
        let (c, late) = (call.clone(), self.late.clone());
        let out = guard::run(slot.limit(), move || {
            let _end = Ends(c, late, key);
            f()
        });
        if let Err(Fault::TimedOut(_)) = &out {
            let mut c = call.lock().unwrap();
            if !c.done {
                c.late = true;
                *self.late.lock().unwrap().entry(key).or_default() += 1;
            }
        }
        match &out {
            Ok(_) => self.mark(key, None),
            Err(f) => {
                eprintln!("agents: {} {}: faulty: {f}", def.id, slot.key());
                self.mark(key, Some(f.to_string()));
            }
        }
        out
    }

    /// Running elsewhere through the guard, failing closed: "can't tell", a timeout and a panic alike
    /// are `Err` (why), and every one of the agent's conversations counts as held elsewhere.
    pub fn elsewhere(&self, def: &AgentDef, probe: impl FnOnce() -> agent_slots::Elsewhere + Send + 'static) -> Result<agent_slots::Elsewhere, String> {
        guard::elsewhere(self.call(def, Slot::Elsewhere, probe))
    }

    fn mark(&self, (kind, slot): (&'static str, Slot), why: Option<String>) {
        let mut faults = self.faults.lock().unwrap();
        let k = (kind, slot.key());
        let changed = match why {
            Some(w) => faults.insert(k, w.clone()).as_ref() != Some(&w),
            None => faults.remove(&k).is_some(),
        };
        drop(faults);
        if changed {
            self.changed.send_modify(|n| *n += 1);
        }
    }

    /// Why this agent's slot is faulty now (`None`: it answers).
    pub fn fault(&self, def: &AgentDef, slot: Slot) -> Option<String> {
        self.faults.lock().unwrap().get(&(def.kind.key(), slot.key())).cloned()
    }

    /// Settings › Agents' lines with each faulty slot marked, on its own line.
    pub fn mark_lines(&self, def: &AgentDef, lines: &mut [wire::SlotLine]) {
        let faults = self.faults.lock().unwrap();
        for l in lines.iter_mut() {
            l.fault = faults.get(&(def.kind.key(), l.slot.as_str())).cloned();
        }
        drop(faults);
        // A fold of its files that failed: on its history line, or its past conversations' for an
        // agent with no history slot of its own.
        let index_fault = def.fold.and_then(|f| self.store.fault(f.id));
        if let Some(why) = index_fault {
            let slot = if def.history.is_some() { Slot::History } else { Slot::Sessions };
            if let Some(l) = lines.iter_mut().find(|l| l.slot == slot.key()) {
                l.fault = Some(match l.fault.take() {
                    Some(w) => format!("{w}; {why}"),
                    None => why,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    static PLAIN_DEF: AgentDef = AgentDef { id: "guard-test", kind: wire::AgentKind::of("guard-test"), ..AgentDef::BASE };

    fn on() -> Arc<SlotGuard> {
        SlotGuard::new()
    }

    /// An agent who declares how it signs in (step 7's tests).
    static SIGNS_IN_DEF: AgentDef = AgentDef {
        id: "signin-test",
        kind: wire::AgentKind::of("signin-test"),
        label: "Sign-in test",
        signs_in: Some(agent_slots::SignsIn { what: "Test login", how: "test login", retry_env: &[] }),
        ..AgentDef::BASE
    };

    /// An agent's sign-in is what it answered over ACP (step 7): until it answers nothing is said; an answer over ACP is
    /// its sign-in, with its entry's words and command, and the methods its `initialize` named on its "Signed in" line;
    /// a later answer without methods keeps them.
    #[test]
    fn signin_acp_is_what_the_agent_answered() {
        static SIGNS: AgentDef = AgentDef {
            id: "signin-asked",
            kind: wire::AgentKind::of("signin-asked"),
            label: "Sign-in test",
            signs_in: Some(agent_slots::SignsIn { what: "Test login", how: "test login", retry_env: &[] }),
            ..AgentDef::BASE
        };
        static NOTHING: AgentDef = AgentDef { id: "signin-none", kind: wire::AgentKind::of("signin-none"), label: "Sign-in test", ..AgentDef::BASE };
        let g = SlotGuard::new();
        assert_eq!(crate::agent::state_of(&g, &SIGNS), None, "nothing said before it answers");
        let line = |d: &'static AgentDef| crate::agent::contract_of(&g, d).into_iter().find(|l| l.slot == "state").unwrap();
        let l = line(&SIGNS);
        assert_eq!((l.offered, l.says.as_str()), (true, "Test login: known when a chat opens (its answer over ACP)"));
        assert!(g.heard(&SIGNS, false, vec!["Log in with Test".into(), "Use an API key".into()]), "changed");
        let s = crate::agent::state_of(&g, &SIGNS).unwrap();
        assert_eq!((s.signed_in, s.what.as_str(), s.how.as_str()), (false, "Test login", "test login"));
        let l = line(&SIGNS);
        assert_eq!((l.offered, l.says.as_str()), (false, "not signed in: run `test login` (it offers: Log in with Test, Use an API key)"));
        assert!(!g.heard(&SIGNS, false, vec![]), "the same answer again changes nothing; the methods are kept");
        assert!(g.heard(&SIGNS, true, vec![]));
        let s = crate::agent::state_of(&g, &SIGNS).unwrap();
        assert_eq!((s.signed_in, s.what.as_str()), (true, "Test login"));
        assert_eq!(line(&SIGNS).says, "Test login");
        assert_eq!(g.methods(&SIGNS), ["Log in with Test", "Use an API key"]);
        // An entry that declares no sign-in, answered "Authentication required": general words, as the start check's;
        // with the methods it named, those.
        g.heard(&NOTHING, false, vec![]);
        let s = crate::agent::state_of(&g, &NOTHING).unwrap();
        assert_eq!((s.what.as_str(), s.how.as_str()), ("its login", "Sign-in test (sign in as it says)"));
        g.heard(&NOTHING, false, vec!["Log in".into()]);
        assert_eq!(crate::agent::state_of(&g, &NOTHING).unwrap().what, "Log in");
    }

    /// The file index is always handed in at the home seam, shared across every agent's reader.
    #[test]
    fn the_file_index_is_handed_in_at_the_home_seam() {
        let home = agent_slots::Home::with_vars(&[], |_| None);
        let g = SlotGuard::new();
        let (a, b) = (g.home(&PLAIN_DEF, &home).index, g.home(&SIGNS_IN_DEF, &home).index);
        assert!(a.is_store() && a == b, "every reader asks the one store");
        let shared = SlotGuard::new_with(Some(g.store()));
        assert_eq!(shared.home(&PLAIN_DEF, &home).index, a, "handed only its own folder, it asks the same store");
    }

    /// A panic is a fault on that slot's line, with the reason; the next answer clears it; the page is told both.
    #[test]
    fn a_fault_marks_the_slot_and_an_answer_clears_it() {
        let g = on();
        let mut told = g.watch();
        assert!(matches!(g.call(&PLAIN_DEF, Slot::History, || -> u8 { panic!("a bad line") }), Err(Fault::Panicked(_))));
        assert!(told.has_changed().unwrap());
        told.mark_unchanged();
        let mut lines = agent_slots::contract(&PLAIN_DEF);
        g.mark_lines(&PLAIN_DEF, &mut lines);
        let faulty: Vec<_> = lines.iter().filter_map(|l| Some((l.slot.as_str(), l.fault.clone()?))).collect();
        assert_eq!(faulty, vec![("history", "it failed (a bad line)".to_owned())]);
        // Another slot of the same agent still answers.
        assert_eq!(g.call(&PLAIN_DEF, Slot::Rules, || 1), Ok(1));
        assert!(!told.has_changed().unwrap());
        assert_eq!(g.call(&PLAIN_DEF, Slot::History, || 2), Ok(2));
        assert!(g.fault(&PLAIN_DEF, Slot::History).is_none() && told.has_changed().unwrap());
    }

    fn rows(_: &agent_slots::Home, cache: &mut agent_slots::SourceCache, _: &std::path::Path) -> Vec<crate::machine::Found> {
        cache.stamp = Some((1, 1));
        Vec::new()
    }
    fn rows_panic(_: &agent_slots::Home, cache: &mut agent_slots::SourceCache, _: &std::path::Path) -> Vec<crate::machine::Found> {
        // Half-written when it fails.
        cache.stamp = Some((2, 2));
        panic!("a scan that fails")
    }
    const fn scanning(scan: fn(&agent_slots::Home, &mut agent_slots::SourceCache, &std::path::Path) -> Vec<crate::machine::Found>) -> AgentDef {
        AgentDef {
            id: "guard-scan",
            kind: wire::AgentKind::of("guard-scan"),
            sessions: Some(agent_slots::SessionsSlot { source: "guard-scan", label: "x", scan, read_only: None, read_only_text: None, bring_in: false, says: "x", running_note: None }),
            ..AgentDef::BASE
        }
    }
    static SCANS: AgentDef = scanning(rows);
    static SCAN_PANICS: AgentDef = scanning(rows_panic);

    /// A scan that panics drops that agent's cache (the next starts from nothing) and lists none of its rows; another
    /// agent's cache is kept.
    #[test]
    fn a_failed_scan_drops_its_cache_only() {
        let (home, scratch) = (agent_slots::Home::with_vars(&[], |_| None), std::env::temp_dir());
        let g = on();
        let (mut mine, mut other) = (agent_slots::SourceCache::default(), agent_slots::SourceCache::default());
        crate::machine::scan_one(&g, &SCANS, &mut other, &home, &scratch);
        assert_eq!(other.stamp, Some((1, 1)));
        mine.stamp = Some((9, 9));
        assert!(crate::machine::scan_one(&g, &SCAN_PANICS, &mut mine, &home, &scratch).is_empty());
        assert_eq!(mine.stamp, None, "the half-written cache was kept");
        assert_eq!(other.stamp, Some((1, 1)));
        assert!(g.fault(&SCAN_PANICS, Slot::Sessions).is_some_and(|w| w.contains("a scan that fails")));
    }

    fn probe_panics(_: &agent_slots::Procs, _: &agent_slots::Home) -> agent_slots::Elsewhere {
        panic!("a probe that fails")
    }
    fn probe_cant_tell(_: &agent_slots::Procs, _: &agent_slots::Home) -> agent_slots::Elsewhere {
        agent_slots::Elsewhere { cant_tell: true, ..Default::default() }
    }
    fn probe_free(_: &agent_slots::Procs, _: &agent_slots::Home) -> agent_slots::Elsewhere {
        agent_slots::Elsewhere::default()
    }

    /// Running elsewhere fails closed through the guard: "can't tell" and a panic hold every one of the agent's chats as
    /// open in another app; an answer is the answer.
    #[test]
    fn running_elsewhere_is_held_closed_by_the_guard() {
        let (g, home) = (on(), agent_slots::Home::with_vars(&[], |_| None));
        let ask = |g: &SlotGuard, p: fn(&agent_slots::Procs, &agent_slots::Home) -> agent_slots::Elsewhere| {
            let h = home.clone();
            g.elsewhere(&PLAIN_DEF, move || p(&agent_slots::Procs::default(), &h))
        };
        assert!(ask(&g, probe_free).is_ok());
        assert!(ask(&g, probe_cant_tell).is_err());
        assert!(ask(&g, probe_panics).is_err());
        let mut live = crate::machine::Live::default();
        live.held.insert(PLAIN_DEF.kind, "x".into());
        assert_eq!(live.get(PLAIN_DEF.kind, "any-chat").as_deref(), Some(agent_slots::guard::HELD));
        assert_eq!(crate::machine::row(&crate::machine::Found { elsewhere: live.get(PLAIN_DEF.kind, "c"), open_elsewhere: true, ..found() }).resumable, false);
    }

    fn found() -> crate::machine::Found {
        crate::machine::Found {
            id: "c".into(),
            kind: PLAIN_DEF.kind,
            source: "guard-test",
            title: "t".into(),
            cwd: "/".into(),
            updated: 0,
            resumable: true,
            note: None,
            elsewhere: None,
            open_elsewhere: false,
            path: None,
            terminal: None,
            ran_in: None,
        }
    }

    /// A call past its slot's limit is a fault, and the slot is not called again until it has answered.
    #[test]
    fn a_late_call_holds_its_slot_until_it_answers() {
        // Elsewhere's limit is 5 s: the call sleeps past it.
        let g = on();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let t = std::time::Instant::now();
        let r = g.call(&PLAIN_DEF, Slot::Elsewhere, move || {
            let _ = wait.recv();
        });
        assert!(matches!(r, Err(Fault::TimedOut(_))) && t.elapsed() >= Slot::Elsewhere.limit());
        assert_eq!(g.call(&PLAIN_DEF, Slot::Elsewhere, || 1), Err(Fault::Busy));
        assert!(g.fault(&PLAIN_DEF, Slot::Elsewhere).is_some_and(|w| w.contains("longer than 5 s")), "the late call's reason stays");
        let _ = go.send(());
        for _ in 0..100 {
            if g.call(&PLAIN_DEF, Slot::Elsewhere, || 1) == Ok(1) {
                assert!(g.fault(&PLAIN_DEF, Slot::Elsewhere).is_none());
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the slot was never called again after its late call answered");
    }

    /// "Past conversations" says what the agent itself lists over ACP once it has answered a
    /// `session/list` (offered; read-only where it can't load one), and stays as before before it
    /// answers or when it doesn't offer `session/list`. Decided by its answer, never its name.
    #[test]
    fn sessions_line_follows_its_own_acp_list() {
        let before = agent_slots::contract(&PLAIN_DEF);
        let sessions = |g: &SlotGuard| {
            let mut lines = before.clone();
            g.sessions_line(&PLAIN_DEF, &mut lines);
            lines
        };
        let list = |loads| Ok(Some(crate::agent::acp::Listed { rows: vec![], loads }));
        let on = SlotGuard::new();
        assert_eq!(sessions(&on), before, "before it answers: as before");
        on.listed(&PLAIN_DEF, Ok(None));
        assert_eq!(sessions(&on), before, "no session/list offered: as before");
        on.listed(&PLAIN_DEF, list(true));
        let after = sessions(&on);
        let l = after.iter().find(|l| l.slot == "sessions").unwrap();
        assert!(l.offered && l.says.contains("lists over ACP (its session/list)") && l.says.ends_with("one can be continued here"), "{l:?}");
        assert_eq!(after.iter().filter(|l| l.slot != "sessions").collect::<Vec<_>>(), before.iter().filter(|l| l.slot != "sessions").collect::<Vec<_>>());
        on.listed(&PLAIN_DEF, list(false));
        let l = sessions(&on).into_iter().find(|l| l.slot == "sessions").unwrap();
        assert!(l.offered && l.says.ends_with("read-only"), "{l:?}");
    }

}
