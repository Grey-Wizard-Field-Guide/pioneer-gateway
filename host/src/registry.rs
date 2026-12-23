//! The agents the host can start, as the page sees them: one per entry in `agent:AGENTS`.
//!
//! Our harness's two agents on disk, `builder` and `agent1`, served over ACP by this repository's
//! `harness-acp`; and Codex and Claude through their published ACP adapters (the same ones the
//! owner's Zed uses), each on the owner's own login on this machine; and Antigravity, whose CLI has
//! its ACP server built in (`agy acp`). Each one's start, sign-in,
//! modes, look, media and what it can do here come from its entry.

use std::path::Path;

use wire::{AgentEntry, AgentId, Availability};

/// Read the agent's sign-in again, as it answered over ACP (step 7), with `login` for its command when it runs on
/// Pioneer's own folder: its sign-in and its "Signed in" line. Not being signed in never stops a start: only a start
/// can tell.
pub fn read_sign_in(g: &crate::agent::SlotGuard, a: &mut AgentEntry, def: &'static crate::agent::AgentDef, login: Option<&str>) {
    let mut sign_in = crate::agent::state_of(g, def);
    if let (Some(s), Some(l)) = (sign_in.as_mut(), login) {
        s.how = l.to_owned();
    }
    a.contract = crate::agent::contract_of(g, def);
    if let (Some(s), Some(line)) = (&sign_in, a.contract.iter_mut().find(|l| l.slot == "state")) {
        if !s.signed_in {
            line.says = crate::agent::not_signed_in(g, def, &s.how);
        }
    }
    a.sign_in = sign_in;
}

/// One agent: what the page sees, and how the host starts it.
#[derive(Debug, Clone)]
pub struct AgentSpec {
    pub entry: AgentEntry,
    /// The program and its arguments. The host runs it with the session's folder as its
    /// working directory and speaks ACP on its stdin/stdout.
    pub argv: Vec<String>,
    /// More of its environment: where the person's own agent is (turn 100), and the adapter's switches.
    pub env: Vec<(String, String)>,
}

impl AgentSpec {
    /// Its entry (every spec is made from one).
    pub fn def(&self) -> &'static crate::agent::AgentDef {
        crate::agent::by_id(&self.entry.id.0).expect("every agent the host offers has an entry")
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentRegistry {
    pub specs: Vec<AgentSpec>,
    /// Every call into an agent's slots goes through it (step 4, `agent-slots-guarded`; off: called as before). Built
    /// here from the flags and shared with everything that calls a slot.
    pub guard: std::sync::Arc<crate::agent::SlotGuard>,
}

/// Checks only: every agent is started as `<program> --for <id> -- <its argv>`, a scripted
/// stand-in that records what it was given and answers without a model ('s conformance checks).
pub const STAND_IN: &str = "PIONEER_CHAT_STAND_IN";

impl AgentRegistry {
    /// The registry this build starts from. `app` is the app's own folder (a release's root, or the working tree), where
    /// an entry's program folder is ([`crate::agent::StartFolders`], B15); `state_dir` holds the settings naming each person's own agent, if set. `native_harness`: the
    /// development flag (`--dev`, owner); without it our harness's agents (builder, agent1) are
    /// not offered, listed or started. `flags`: the development flags that are on (rule 8); an entry behind a flag
    /// that is off is not offered, listed, probed or started either, as if it were not in `AGENTS`.
    pub fn starting(app: &Path, state_dir: &Path, native_harness: bool, flags: &wire::DevFlags) -> Self {
        Self::starting_with(app, state_dir, native_harness, flags, Some(crate::agent::index::Store::of_instance(state_dir)))
    }

    /// [`Self::starting`], its guard handing the readers `store`: the instance's one store, shared
    /// by every registry found again while it runs ("Check agent harness").
    pub fn starting_with(app: &Path, state_dir: &Path, native_harness: bool, flags: &wire::DevFlags, store: Option<std::sync::Arc<crate::agent::index::Store>>) -> Self {
        let offered: Vec<&'static crate::agent::AgentDef> = crate::agent::AGENTS
            .iter()
            .copied()
            .filter(|d| native_harness || d.checkout.is_none())
            .filter(|d| crate::agent::offered(d, flags))
            .collect();
        let guard = crate::agent::SlotGuard::new_with(store);
        let g = &*guard;
        let stand_in = std::env::var(STAND_IN).ok().filter(|p| !p.is_empty());
        let at = crate::agent::folders_at(app, state_dir);
        // The person's own agents, found at once (each a login shell and a `--version`).
        let found: Vec<Option<crate::agent::own::Found>> = std::thread::scope(|s| {
            let jobs: Vec<_> = offered
                .iter()
                .map(|&d| {
                    s.spawn(move || {
                        let own = d.own.as_ref()?;
                        // Its pin missing or unreadable: nothing is looked for, and it is not offered (below).
                        let minimum = &d.pin().ok()?.minimum;
                        let setting = crate::settings::read_value(state_dir, own.setting).and_then(|v| v.as_str().map(str::to_owned));
                        let f = crate::agent::own::find(own.program, setting.as_deref(), minimum);
                        eprintln!("agents: {} {}", d.id, match &f {
                            crate::agent::own::Found::Ready { path, version } => format!("{version} at {}", path.display()),
                            crate::agent::own::Found::NotInstalled => format!("not installed (looked for {})", setting.as_deref().unwrap_or(own.program)),
                            crate::agent::own::Found::TooOld { path, has } => format!("{} at {} is older than {minimum}", has.as_deref().unwrap_or("an unknown version"), path.display()),
                            crate::agent::own::Found::Unread { path, exit } => format!("at {}, its version unread (--version exit {}); offered, the minimum {minimum} not checked", path.display(), exit.map_or("none".into(), |c| c.to_string())),
                        });
                        Some(f)
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().ok().flatten()).collect()
        });
        let specs = offered
            .into_iter()
            .zip(found)
            .map(|(d, found)| {
                let sign_in = crate::agent::state_of(g, d);
                let mut env = Vec::new();
                // An entry with an `own` slot whose pin is missing or does not read is not offered: Settings › Agents
                // says why (step 3; never a panic).
                let pin = d.own.as_ref().map(|_| d.pin());
                // Its program, through the guard: one that can't be read is not offered, and says why.
                // Given only the folders its own entry names (B15).
                let given = crate::agent::start_folders(d, &at);
                let argv = g.call(d, crate::agent::Slot::Start, move || d.launch_argv(given.program())).map_err(|f| format!("faulty: {f}"));
                let availability = match (&found, &sign_in, &pin) {
                    (_, _, Some(Err(why))) => Availability::Unavailable { reason: why.clone() },
                    _ if argv.is_err() => Availability::Unavailable { reason: argv.clone().err().unwrap_or_default() },
                    (Some(f @ (crate::agent::own::Found::NotInstalled | crate::agent::own::Found::TooOld { .. })), _, Some(Ok(p))) => f.availability(&p.minimum),
                    _ => Availability::Ready,
                };
                let mut argv = argv.unwrap_or_default();
                // Found with its version unread (`agent-version-unread-shown` on only): handed as found, as a ready one is.
                if let (Some(own), Some(crate::agent::own::Found::Ready { path, .. } | crate::agent::own::Found::Unread { path, .. })) = (&d.own, &found) {
                    match own.hand {
                        crate::agent::own::Hand::Env(var) => env.push((var.to_owned(), path.display().to_string())),
                        // An agent that speaks ACP itself: the person's own install is the program started.
                        crate::agent::own::Hand::Program => {
                            if let Some(first) = argv.first_mut() {
                                *first = path.display().to_string();
                            }
                        }
                    }
                    env.extend(own.extra_env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
                }
                if let Some(p) = &stand_in {
                    argv = [vec![p.clone(), "--for".into(), d.id.into(), "--".into()], argv].concat();
                }
                let mut entry = AgentEntry {
                    id: AgentId(d.id.to_owned()),
                    kind: d.kind,
                    label: d.label.to_owned(),
                    availability,
                    modes: crate::agent::modes_of(g, d),
                    sign_in,
                    source: g.call(d, crate::agent::Slot::Start, move || d.launch_source()).ok(),
                    models: vec![],
                    efforts: vec![],
                    look: Some(crate::agent::look(d)),
                    contract: crate::agent::contract_of(g, d),
                    media: Some(crate::agent::media(d)),
                    preset_modes: !crate::agent::modes_of(g, d).is_empty(),
                    learns_options: d.learns_options,
                    reviews: d.reviews,
                    rules_here: Some(crate::agent::rules_here(d)),
                    sessions: crate::agent::sessions(d),
                    folder: None,
                    guide: None,
                    shows_pages: false,
                    mcp_bounded_approval: false,
                    memory_label: None,
                    permission_meta: None,
                    page_marker: None,
                    memory_capture: None,
                    version_unread: None,
                    observed_capabilities: None,
                    declared_protocol: None,
                };
                // What the page draws the agent from (step 3), its permission extension's key (step 6) and its older page
                // marker (B14).
                crate::agent::look_from_entry(d, &mut entry);
                crate::agent::branches_for_page(d, &mut entry);
                crate::agent::pages_for_page(d, &mut entry);
                // How its chats reach the memory, as declared, with `agents-declare-route-and-label` on; nothing with it off.
                crate::agent::capture_for_page(d, &mut entry, flags);
                // Its version unread.
                if let Some(crate::agent::own::Found::Unread { exit, .. }) = &found {
                    entry.version_unread = Some(wire::VersionUnread { exit: *exit });
                }
                AgentSpec { entry, argv, env }
            })
            .collect();
        Self { specs, guard }
    }

    pub fn entries(&self) -> Vec<AgentEntry> {
        self.specs.iter().map(|s| s.entry.clone()).collect()
    }

    pub fn get(&self, id: &AgentId) -> Option<&AgentSpec> {
        self.specs.iter().find(|s| &s.entry.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(r: &AgentRegistry) -> Vec<String> {
        r.specs.iter().map(|s| s.entry.id.0.clone()).collect()
    }

    /// All 5 built-in agents are offered unconditionally with `DevFlags::none()` once Antigravity graduated
    /// (and without `--dev`, all 3 external agents: codex, claude, antigravity).
    #[test]
    fn all_builtin_agents_are_offered_with_zero_flags() {
        let state = std::env::temp_dir().join(format!("devflags-registry-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let all = AgentRegistry::starting(Path::new("/APP"), &state, true, &wire::DevFlags::none());
        assert_eq!(ids(&all), vec!["harness/builder", "harness/agent1", "codex", "claude", "antigravity"]);
        let plain = AgentRegistry::starting(Path::new("/APP"), &state, false, &wire::DevFlags::none());
        assert_eq!(ids(&plain), vec!["codex", "claude", "antigravity"]);
        let _ = std::fs::remove_dir_all(&state);
    }

    /// B14: the page is sent the older page marker of each agent that has one, and only of one that shows pages.
    #[test]
    fn the_page_marker_is_sent() {
        let state = std::env::temp_dir().join(format!("pagemarker-registry-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let on = AgentRegistry::starting(Path::new("/APP"), &state, true, &wire::DevFlags::none());
        let marker = |id: &str| on.get(&AgentId(id.into())).unwrap().entry.page_marker.clone();
        assert_eq!(marker("codex").as_deref(), Some("::codex-inline-vis{"));
        assert_eq!((marker("claude"), marker("harness/builder")), (None, None));
        let _ = std::fs::remove_dir_all(&state);
    }

    /// Settings › Memory receives how each agent's chats reach the memory, as its entry declares.
    #[test]
    fn the_declared_capture_is_sent() {
        let state = std::env::temp_dir().join(format!("capture-registry-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let on = AgentRegistry::starting(Path::new("/APP"), &state, true, &wire::DevFlags::none());
        let capture = |id: &str| on.get(&AgentId(id.into())).unwrap().entry.memory_capture;
        use wire::MemoryCapture::{OwnFiles, Record};
        assert_eq!((capture("claude"), capture("codex")), (Some(OwnFiles), Some(OwnFiles)));
        assert_eq!((capture("harness/builder"), capture("antigravity")), (Some(Record), Some(Record)));
        let _ = std::fs::remove_dir_all(&state);
    }

    /// Step 3: the page is sent each entry's icon path data, image limit, "show this page", memory label and
    /// permission extension's key, with no flag (the page's own branches went with `agent-look-from-entry`).
    #[test]
    fn the_look_from_the_entry_is_sent() {
        let state = std::env::temp_dir().join(format!("lookfromentry-registry-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let on = AgentRegistry::starting(Path::new("/APP"), &state, true, &wire::DevFlags::none());
        let e = |id: &str| on.get(&AgentId(id.into())).unwrap().entry.clone();
        assert!(e("claude").look.unwrap().path.starts_with("M8 3.3v9.4"));
        assert_eq!(e("claude").media.unwrap().image_limit, Some(10 * 1024 * 1024));
        assert!(e("codex").shows_pages && !e("claude").shows_pages);
        assert!(e("antigravity").mcp_bounded_approval && !e("codex").mcp_bounded_approval && !e("claude").mcp_bounded_approval);
        assert_eq!(e("claude").memory_label.as_deref(), Some("claude-code"));
        assert_eq!((e("harness/builder").permission_meta.as_deref(), e("claude").permission_meta), (Some("harness"), None));
        // zed-threads removed before 0.1.0: no read-only sources ship.
        assert!(crate::agent::source_looks().is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }

    /// B15: each agent is given only the folders its own entry names (our harness gets `harness-acp/`,
    /// external agents get none).
    #[test]
    fn each_agent_is_given_only_its_own_folders() {
        let state = std::env::temp_dir().join(format!("startfolders-registry-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let on = AgentRegistry::starting(Path::new("/APP"), &state, true, &wire::DevFlags::none());
        let argv = |r: &AgentRegistry, id: &str| r.get(&AgentId(id.into())).unwrap().argv.clone();
        for id in ["harness/builder", "harness/agent1", "codex", "claude", "antigravity"] {
            let uses = argv(&on, id).iter().any(|a| a.starts_with("/APP"));
            assert_eq!(uses, id.starts_with("harness/"), "{id}: {:?}", argv(&on, id));
        }
        assert!(argv(&on, "harness/builder").contains(&"/APP/harness-acp".to_owned()));
        let at = crate::agent::folders_at(Path::new("/APP"), &state);
        for d in crate::agent::AGENTS {
            let given = crate::agent::start_folders(d, &at);
            if d.checkout.is_some() {
                assert_eq!((given.program.as_deref(), given.sessions, given.review), (Some(Path::new("/APP/harness-acp")), Some(state.join("harness-sessions")), Some(state.join("review"))), "{}", d.id);
            } else {
                assert_eq!(given, crate::agent::GivenFolders::default(), "{}: none of another agent's folders", d.id);
            }
        }
        let _ = std::fs::remove_dir_all(&state);
    }

    /// Rule 8: the per-entry `flag` mechanism stays live for future flagged agents (e.g. `agent-opencode`),
    /// while all 5 built-in agents are now unflagged.
    #[test]
    fn offered_reads_the_entrys_flag() {
        static FLAGGED: crate::agent::AgentDef = crate::agent::AgentDef {
            id: "future-agent",
            kind: wire::AgentKind::of("future-agent"),
            pin: Some("[future-agent]\nminimum = \"1.0.0\"\nflag = \"agent-future\"\n"),
            ..crate::agent::AgentDef::BASE
        };
        assert_eq!(FLAGGED.flag(), Some("agent-future"));
        assert!(!crate::agent::offered(&FLAGGED, &wire::DevFlags::none()));
        let (on, unknown) = wire::DevFlags::parse_with(["agent-future"], &["agent-future"]);
        assert!(unknown.is_empty() && crate::agent::offered(&FLAGGED, &on));
        for id in ["harness/builder", "harness/agent1", "codex", "claude", "antigravity"] {
            let d = crate::agent::by_id(id).unwrap();
            assert!(d.flag().is_none() && crate::agent::offered(d, &wire::DevFlags::none()), "{id} is behind no flag");
        }
    }
}
