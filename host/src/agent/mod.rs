//! Every agent in one place: one declared entry per agent, as the widget registry
//! declares each kind of pane.
//!
//! The live conversation stays plain ACP (`agents.rs`). Everything around it reads the agent's entry
//! and never asks which agent it is: how it starts, whether it is installed and signed in, what the
//! host adjusts on the wire, mid-turn messages, what the message box may send, its past
//! conversations, reading one without starting it, a finished sub-agent's record, which of its
//! conversations another program runs now, where its "always" answers live, who captures it for the
//! memory, and how it is shown. Each slot is filled, or declared not offered with the words the app
//! shows. The entry and its slots are `agent-slots`; each agent's slots live in a crate of its own, and the list of
//! them is the generated crate `agents` (`agents/generate.py`, step 3): this module names no agent.
//! Adding an agent: `ADDING-AN-AGENT.md` at the repository's root.

pub mod acp;
pub mod ask;
pub mod folder;
pub mod guard;
pub mod index;
pub mod own;
pub mod report;

pub use guard::SlotGuard;

pub use agent_slots::*;

/// Send `SIGKILL` to the process group led by `pid` (spawned with `.process_group(0)`).
/// Refuses `pid <= 1` or values that do not fit in `i32` so this can never signal PID `0`
/// (the caller's own group) or `-1` (every process owned by the user). On Linux, calls
/// `libc::killpg` directly instead of shelling out to `kill` (avoiding procps option parsing
/// quirks where `-1xxx` without `--` is misparsed as `-1`).
pub(crate) fn kill_process_group(pid: u32) -> bool {
    let Ok(pgid) = i32::try_from(pid) else {
        return false;
    };
    if pgid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `pgid > 1` is a valid positive process group ID; `SIGKILL` has no memory invariants.
        unsafe { libc::killpg(pgid, libc::SIGKILL) == 0 }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
        false
    }
}

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde_json::Value;
use wire::{AgentKind, AgentRule, SubagentAbout};

use crate::machine::Found;

/// Every agent, in the order New chat offers them, as loaded: the generated list (`agents/src/lib.rs`) with the changes
/// whose flags the Gateway started with applied, once, at `agents:load` (the route,; `main.rs`).
pub use ::agents::LOADED as AGENTS;

/// Every read-only source that is not an agent (Zed's threads), the generated list beside the agents (B8 to B10).
pub use ::agents::SOURCES;

/// The read-only source whose rows are listed in Recent under `key`; `None`: no source's (an agent's, or none).
pub fn source(key: &str) -> Option<&'static source::SourceDef> {
    SOURCES.iter().copied().find(|s| s.key == key)
}

/// The apps that run agents, as the read-only sources declare them, in the list's order (B9: "Live in …").
pub fn source_apps() -> Vec<(&'static str, &'static str)> {
    SOURCES.iter().flat_map(|s| s.apps.iter().copied()).collect()
}

/// The read-only sources as the page is sent them (B8 to B10): each one's Recent source, kind, name and what its rows
/// are called.
pub fn read_only_sources() -> Vec<wire::ReadOnlySource> {
    SOURCES.iter().map(|s| wire::ReadOnlySource { source: s.key.into(), kind: s.kind, name: s.name.into(), called: s.called.into() }).collect()
}

/// Where every agent keeps its records on this machine, from the environment: `$HOME` and each agent's own folder, as
/// its entry declares it (AH-H17, step 6).
pub fn home() -> Home {
    Home::env(&AGENTS)
}

pub fn by_id(id: &str) -> Option<&'static AgentDef> {
    AGENTS.iter().copied().find(|d| d.id == id)
}

/// Whether the entry is offered with these development flags (rule 8): an entry behind a flag that is off is not
/// offered anywhere (New chat, the rail, Settings, the registry, a start), as if it were not in [`AGENTS`].
pub fn offered(d: &AgentDef, flags: &wire::DevFlags) -> bool {
    d.flag().is_none_or(|f| flags.on(f))
}

/// The development flags the agents' own entries declare (B13): the flag an entry is behind (its `agent.toml`'s
/// `flag`) and the flags of its changes the owner sees (its `changes`, the route), each once, in the list's
/// order, and no other (an agent's behaviour is switched by no other flag, and only at the list's load: the standard
/// the editor's guard, check 3). They are its entry's, never in the shared list (`wire:devflags:KNOWN`); the
/// Gateway knows them from here.
pub fn entry_flags() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    // The list as written: these are read before the list is loaded (they decide which flags are on), and are the
    // same in both.
    for f in ::agents::AGENTS.iter().flat_map(|d| d.flag().into_iter().chain(d.change_flags())) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Entry-level flags declared by built-in agent manifests (`flag = "..."`) that graduate ON by default
/// on clean installs when `PIONEER_CHAT_DEV_FLAGS` is unset (excluding experimental per-agent `changes` flags).
pub fn default_on_entry_flags() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for f in ::agents::AGENTS.iter().filter_map(|d| d.flag()) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Loads the agents' list once, with the flags the Gateway started with (`agents::load`, the one seam where an entry's
/// changes are picked: the route). `Err` in words when the list was read before: it stays as written.
pub fn load_list(flags: &wire::DevFlags) -> Result<(), String> {
    ::agents::load(|f| flags.on(f))
}

/// The flags `names` turns on, the agents' own flags known too ([`entry_flags`]); names that are no flag are ignored.
pub fn dev_flags<'a>(names: impl IntoIterator<Item = &'a str>) -> wire::DevFlags {
    wire::DevFlags::parse_with(names, &entry_flags()).0
}

/// Every flag on, the agents' own too: the checks of every entry (never a running instance's set).
pub fn all_flags() -> wire::DevFlags {
    wire::DevFlags::all_with(&entry_flags())
}

/// The words a chat of an agent that is turned off says when it is opened, prompted or forked.
pub const TURNED_OFF: &str = "this agent is turned off";

/// The entry for a kind of agent (the first, for our harness's two): its records, probes and look
/// are the kind's.
pub fn of_kind(kind: AgentKind) -> Option<&'static AgentDef> {
    AGENTS.iter().copied().find(|d| d.kind == kind)
}

/// The words a saved chat says when no entry has its agent any more (audit, 8): it is listed and reads, read-only,
/// never started or continued; its files and its memory are untouched.
pub const REMOVED: &str = "agent removed";

/// Whether a conversation of `def` found on the machine can be brought in and continued here: its past
/// conversations' slot says so; with `agent-acp-first` on (step 8), once it has listed over ACP, whether it loads one
/// (`loadSession`), so an agent with no reader of its own (Antigravity) brings in the chats made in its own app.
pub fn brings_in(g: &SlotGuard, def: &AgentDef) -> bool {
    g.first(def, || def.sessions.as_ref().is_some_and(|s| s.bring_in), |l, _| l.loads)
}

/// Whether the Gateway brings `def`'s chats in from elsewhere (listing them in the rail, starting a probe before it opens
/// one): its reader's setting.
pub fn brings_in_here(_g: &SlotGuard, def: &AgentDef) -> bool {
    def.sessions.as_ref().is_some_and(|x| x.bring_in)
}

/// One entry per kind: who scans records and probes processes (our harness's two agents share).
pub fn families() -> impl Iterator<Item = &'static AgentDef> {
    let mut seen = HashSet::new();
    AGENTS.iter().copied().filter(move |d| seen.insert(d.kind))
}

/// What the page reads from the registry: its look and its media.
pub fn look(def: &AgentDef) -> wire::AgentLook {
    let l = def.look;
    wire::AgentLook { name: l.name.into(), short: l.short.into(), icon: l.icon.into(), colour: l.colour.into(), hex: l.hex.into(), path: String::new() }
}

/// What the page draws an agent from (step 3, Plugin principles 1): its icon's path data, its image limit, whether it
/// shows pages, its memory label.
pub fn look_from_entry(def: &AgentDef, entry: &mut wire::AgentEntry) {
    if let Some(l) = entry.look.as_mut() {
        l.path = def.look.path.into();
    }
    if let Some(m) = entry.media.as_mut() {
        m.image_limit = def.media.image_limit.map(|n| n as u64);
    }
    entry.shows_pages = def.quirks.shows_pages;
    entry.mcp_bounded_approval = def.quirks.mcp_bounded_approval;
    entry.memory_label = def.memory.label().map(str::to_owned);
}

/// What the page reads from the entry (step 6): the key of its permission-request extension.
pub fn branches_for_page(def: &AgentDef, entry: &mut wire::AgentEntry) {
    entry.permission_meta = def.permission_meta.map(str::to_owned);
}

/// What the page reads from the entry (B14): the opening of its older page reference, read in its own chats' replies
/// only.
pub fn pages_for_page(def: &AgentDef, entry: &mut wire::AgentEntry) {
    entry.page_marker = def.page_marker.filter(|_| def.quirks.shows_pages).map(str::to_owned);
}

/// What the page reads from the entry (Settings › Memory): how its chats reach the memory, as the entry declares
/// ([`crate::memory::capture_of`]).
pub fn capture_for_page(def: &AgentDef, entry: &mut wire::AgentEntry, _flags: &wire::DevFlags) {
    entry.memory_capture = crate::memory::capture_of(true, def).map(|c| match c {
        Capture::OwnFiles { .. } => wire::MemoryCapture::OwnFiles,
        Capture::Record { .. } => wire::MemoryCapture::Record,
    });
}

/// How the sources that are not agents are shown (Zed's threads, its own drawing).
pub fn source_looks() -> Vec<wire::SourceLook> {
    SOURCES
        .iter()
        .map(|s| {
            let l = s.look;
            wire::SourceLook {
                kind: s.kind,
                look: wire::AgentLook { name: l.name.into(), short: l.short.into(), icon: l.icon.into(), colour: l.colour.into(), hex: l.hex.into(), path: l.path.into() },
            }
        })
        .collect()
}

pub fn rules_here(def: &AgentDef) -> wire::RulesHere {
    let h = def.rules.here();
    wire::RulesHere {
        source: h.source.into(),
        none: h.none.into(),
        some: h.some.into(),
        every_folder: h.every_folder,
        shared: h.shared,
        shared_title: h.shared_title.into(),
    }
}

pub fn sessions(def: &AgentDef) -> Option<wire::SessionsInfo> {
    let s = def.sessions.as_ref()?;
    Some(wire::SessionsInfo { source: s.source.into(), label: s.label.into(), bring_in: s.bring_in })
}

pub fn media(def: &AgentDef) -> wire::MediaCaps {
    wire::MediaCaps { images: def.media.images, files: def.media.files, blobs: def.media.blobs, image_limit: None }
}

/// A folder's placeholder in [`describe_all`]: `$` and its name in capitals, `-` as `_`.
fn placeholder(name: Option<&str>) -> String {
    format!("${}", name.unwrap_or_default().to_uppercase().replace('-', "_"))
}

/// Every entry as data, for the conformance checks generated from them: what each slot
/// holds, so a check can lay out invented records and know what to expect.
pub fn describe_all() -> Value {
    let all: Vec<Value> = AGENTS
        .iter()
        .map(|d| {
            serde_json::json!({
                "id": d.id,
                "kind": d.kind.key(),
                "label": d.label,
                // Its program's folder as a placeholder named for the folder its entry names (`$PROGRAM_FOLDER`).
                "argv": d.launch_argv(Path::new(&placeholder(d.start_folders.program.or_else(|| AGENTS.iter().find_map(|a| a.start_folders.program))))),
                "per_folder": d.launch.per_folder.is_some(),
                // How the registry starts it, in full (checks/acp_matrix.py starts each agent from this): the
                // folder's arguments with placeholders, and how the person's own agent is given: in its adapter's
                // variable (`env`), or as the program itself (`in_argv`: it replaces `argv[0]`).
                "launch": {
                    "per_folder_args": d.launch.per_folder.map(|f| f(&LaunchCtx {
                        folder: "$FOLDER",
                        mode: "$MODE".into(),
                        review_dir: Path::new("$REVIEW_DIR"),
                        session_dir: Path::new("$SESSION_DIR"),
                    })),
                    "own": d.own.as_ref().map(|o| serde_json::json!({
                        "program": o.program,
                        "setting": o.setting,
                        "env": match o.hand { own::Hand::Env(v) => Some(v), own::Hand::Program => None },
                        "in_argv": o.hand == own::Hand::Program,
                        "extra_env": o.extra_env.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect::<serde_json::Map<_, _>>(),
                        "minimum": d.pin().map(|p| p.minimum.clone()).unwrap_or_default(),
                    })),
                },
                // The development flag it is behind (rule 8), if any: a check host turns it on to check the entry.
                "flag": d.flag(),
                "source": d.launch_source(),
                "steering": matches!(d.steering, Offered::Yes(_)),
                "media": media(d),
                "sessions": sessions(d),
                "history": d.history.is_some(),
                "subagents": d.subagents.as_ref().map(|s| serde_json::json!({"keyed": s.key.is_some()})),
                "fork": d.fork.as_ref().map(|f| serde_json::json!({"then_load": f.then_load})),
                "elsewhere": d.elsewhere.as_ref().map(|e| serde_json::json!({"runs": e.run_row.is_some()})),
                "rules": match &d.rules {
                    RulesSource::Host(..) => serde_json::json!({"host": true}),
                    RulesSource::Files { prefix, revoke, .. } => serde_json::json!({"prefix": prefix, "revoke": revoke.is_some()}),
                },
                "memory": serde_json::json!({ "route": d.memory.route(), "label": d.memory.label() }),
                // The folders its entry names (B15) and the checkout it runs from: what a release ships and builds in
                // (deploy/release and deploy/archive read these with `release-reads-agent-entries`, B16).
                "start_folders": {"program": d.start_folders.program, "sessions": d.start_folders.sessions, "review": d.start_folders.review},
                "checkout": d.checkout.map(|c| serde_json::json!({"option": c.option, "build_var": c.build_var, "built_in": c.built_in})),
                "look": look(d),
                "contract": contract(d),
            })
        })
        .collect();
    Value::Array(all)
}

// ---- The features' way in: each asks the entry, never which agent it is ----
//
// Each call into an agent's slot goes through the guard's one seam, `SlotGuard::call` (step 4, behind
// `agent-slots-guarded`): off, called here as before; on, a fault gives what the agent gives when it has nothing.
// Where a slot has an answer-shaped form (step 5, behind `agent-slots-general`), `SlotGuard::shaped` chooses today's
// reader or it, in each call below and nowhere else. Every call that hands a reader a home hands it `SlotGuard::home`'s
// (step 6, behind `agent-slots-branches`): the whole home, or only that agent's own folder.

/// A conversation's own file (`None`: this agent has none). Memory's: the file its client is given, whose send lock the
/// agent's entry keys (`memory.rs`, step 6), read the same with `agent-slots-general` on or off.
pub fn history_file(g: &SlotGuard, kind: AgentKind, home: &Home, id: &str, found: Option<&Found>) -> Option<PathBuf> {
    let d = of_kind(kind)?;
    let file = d.history.as_ref()?.file;
    let (home, id, found) = (g.home(d, home), id.to_owned(), found.cloned());
    g.call(d, Slot::History, move || file(&home, &id, found.as_ref())).ok().flatten()
}

/// Where a conversation's history is, opened at `from`, to be followed without starting it (`None`: this agent has
/// none to read yet).
pub fn history_place(g: &SlotGuard, kind: AgentKind, home: &Home, id: &str, found: Option<&Found>, from: history::From) -> Option<crate::mirror::Place> {
    let d = of_kind(kind)?;
    let open = d.history.as_ref()?.open;
    let (home, id, found) = (g.home(d, home), id.to_owned(), found.cloned());
    let at = g.call(d, Slot::History, move || open(&home, &id, found.as_ref(), from)).ok().flatten()?;
    Some(crate::mirror::Place { path: at.source, offset: at.offset, here: false, open_turn: at.open_turn })
}

/// A sub-agent answered whole (step 5): its key, title and task, and where its events start.
fn child(g: &SlotGuard, d: &'static AgentDef, home: &Home, parent: &str, name: &str) -> Option<history::Child> {
    let child = d.subagents.as_ref()?.child;
    let (home, parent, name) = (g.home(d, home), parent.to_owned(), name.to_owned());
    g.call(d, Slot::Subagents, move || child(&home, &parent, &name)).ok().flatten()
}

/// A finished sub-agent's own record: where its events start.
pub fn subagent_file(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<PathBuf> {
    let d = of_kind(kind)?;
    let _ = d.subagents.as_ref()?;
    child(g, d, home, parent, child_id).map(|c| c.at.source)
}

/// A finished sub-agent's events, read without starting it through its guarded stream.
pub fn subagent_events(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Vec<crate::mirror::Ev> {
    subagent_events_in(g, kind, home, parent, child_id, &crate::mirror::SubPlaces::default())
}

/// [`subagent_events`] going on from the place `subs` kept for the sub-agent's record (C5): a second
/// open reads only what was appended since.
pub fn subagent_events_in(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str, subs: &crate::mirror::SubPlaces) -> Vec<crate::mirror::Ev> {
    let Some(d) = of_kind(kind) else { return Vec::new() };
    let Some(s) = d.subagents.as_ref() else { return Vec::new() };
    let Some(c) = child(g, d, home, parent, child_id) else { return Vec::new() };
    let follow = s.follow;
    subs.read(kind, c.at, |at| {
        let (from, back) = (at.clone(), at.clone());
        let got = g.follow(d, Slot::Subagents, move || follow(from));
        let next = got.at().cloned();
        (got.events(), next.unwrap_or(back))
    })
}

/// A finished sub-agent's title and task, from its parent's entry.
pub fn subagent_about(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<SubagentAbout> {
    let d = of_kind(kind)?;
    let _ = d.subagents.as_ref()?;
    child(g, d, home, parent, child_id)?.about
}

/// The one name of a sub-agent however it was named (`None`: the agent names each once). Its key slot, through the
/// guard: never the whole child. The key comes from the sub-agent's own small files, never its parent's conversation.
pub fn subagent_key(g: &SlotGuard, kind: AgentKind, home: &Home, parent: &str, child_id: &str) -> Option<String> {
    let d = of_kind(kind)?;
    let key = d.subagents.as_ref()?.key?;
    let (home, parent, child) = (g.home(d, home), parent.to_owned(), child_id.to_owned());
    g.call(d, Slot::Subagents, move || key(&home, &parent, &child)).ok().flatten()
}

/// What runs elsewhere now, for every agent that can tell; `Err` (why): it couldn't, so every one of
/// its conversations is held as open elsewhere (fails closed).
pub fn elsewhere(g: &SlotGuard, home: &Home) -> HashMap<AgentKind, Result<Elsewhere, String>> {
    // The apps that run agents are the read-only sources' (B9), asked before each agent's own words.
    let procs = std::sync::Arc::new(Procs { apps: source_apps(), ..Procs::now() });
    families()
        .filter_map(|d| {
            let probe = d.elsewhere.as_ref()?.checked;
            let (procs, home) = (procs.clone(), g.home(d, home));
            Some((d.kind, g.elsewhere(d, move || probe(&procs, &home))))
        })
        .collect()
}

/// Every "always" answer that holds in `folder`, from every agent that keeps its own (Claude's,
/// then Codex's, as before).
pub fn rules(g: &SlotGuard, home: &Home, folder: &Path) -> Vec<AgentRule> {
    families()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|d| match &d.rules {
            RulesSource::Files { read, .. } => {
                let (read, home, folder) = (*read, g.home(d, home), folder.to_path_buf());
                Some(g.call(d, Slot::Rules, move || read(&home, &folder)).unwrap_or_default())
            }
            RulesSource::Host(..) => None,
        })
        .flatten()
        .collect()
}

/// Settings › Agents' lines for an entry (`contract_signed`, which asks its start and its sign-in), through the guard;
/// a fault gives each line "not read". Its "Signed in" line is what the agent answered over ACP (step 7).
pub fn contract_of(g: &SlotGuard, def: &'static AgentDef) -> Vec<wire::SlotLine> {
    let not_read = |_| Slot::ALL.iter().map(|s| wire::SlotLine { slot: s.key().into(), name: s.name().into(), offered: false, says: "not read".into(), fault: None }).collect();
    let acp = g.sign_in(def);
    let out = acp.as_ref().filter(|s| !s.signed_in).map(|s| s.how.clone());
    let mut lines = g.call(def, Slot::State, move || agent_slots::contract_signed(def, || acp)).unwrap_or_else(not_read);
    // Not signed in: with the sign-in methods it named over ACP.
    if let (Some(how), Some(line)) = (out, lines.iter_mut().find(|l| l.slot == Slot::State.key())) {
        line.says = not_signed_in(g, def, &how);
    }
    lines
}

/// Its "Signed in" line when it is not signed in, with `how` its command: and, where it named its sign-in methods over
/// ACP (step 7), those.
pub fn not_signed_in(g: &SlotGuard, def: &AgentDef, how: &str) -> String {
    let methods = g.methods(def);
    if methods.is_empty() { format!("not signed in: run `{how}`") } else { format!("not signed in: run `{how}` (it offers: {})", methods.join(", ")) }
}

/// Its sign-in: what it answered over ACP (step 7); its files are not read.
pub fn state_of(g: &SlotGuard, def: &AgentDef) -> Option<wire::SignIn> {
    g.sign_in(def)
}

/// Its modes known before a chat, through the guard (a fault: none known).
pub fn modes_of(g: &SlotGuard, def: &AgentDef) -> Vec<wire::ModeInfo> {
    g.call(def, Slot::Start, def.modes).unwrap_or_default()
}

/// The agent that keeps a rule in its own files, by the rule's id (its entry's prefix: `claude:`, `codex:`); `None`: a
/// rule this app keeps.
pub fn rules_owner(id: &str) -> Option<&'static AgentDef> {
    families().find(|d| matches!(&d.rules, RulesSource::Files { prefix, .. } if id.starts_with(prefix)))
}

/// Where the Gateway keeps the folders an entry may name ([`StartFolders`]): the app's own folder (`app`: a release's
/// root, or the working tree), this instance's state folder, and its review folder in it (where Review changes reads).
pub fn folders_at(app: &Path, state: &Path) -> FoldersAt {
    FoldersAt { app: app.to_path_buf(), state: state.to_path_buf(), review: state.join("review") }
}

/// The folders `def`'s start is handed, found in `at`: only the ones its own entry names ([`StartFolders::find`]),
/// none for an entry that names none. Every start's folders come from here, and nowhere else (B15).
pub fn start_folders(def: &AgentDef, at: &FoldersAt) -> GivenFolders {
    def.start_folders.find(at)
}

/// The Gateway's own option naming the checkout agents run from, and the checkout its build names (their entries'
/// [`Checkout`]: `option`, `built_in`; B15); `None`: no agent runs from one.
pub fn checkout_option() -> Option<(&'static str, Option<&'static str>)> {
    // The list as written: the Gateway's own options are read before its flags, so before the list is loaded.
    ::agents::AGENTS.iter().find_map(|d| d.checkout).map(|c| (c.option, c.built_in))
}

/// The Gateway's start-up line for the agents that run from a checkout (their entries' `checkout`: our harness's),
/// offered only with the development flag (`dev`), from `repo`; `None`: no agent runs from one.
pub fn checkout_line(dev: bool, repo: &Path) -> Option<String> {
    let from: Vec<&AgentDef> = AGENTS.iter().copied().filter(|d| d.checkout.is_some()).collect();
    let c = from.first()?.checkout?;
    let names = from.iter().map(|d| d.label).collect::<Vec<_>>().join(" and ");
    Some(format!(
        "{}: {}",
        c.called,
        if dev { format!("on (--dev; checkout {})", if repo.as_os_str().is_empty() { "none configured".into() } else { repo.display().to_string() }) } else { format!("off (no --dev): {names} are not offered") }
    ))
}

/// Take one rule out of the file its agent keeps it in. Returns whether it was found.
pub fn revoke(id: &str) -> Result<bool, String> {
    for d in families() {
        if let RulesSource::Files { prefix, revoke, .. } = &d.rules {
            if id.starts_with(prefix) {
                return match revoke {
                    Some(r) => r(id),
                    None => Err(format!("revoke it in {} itself", d.look.name)),
                };
            }
        }
    }
    Ok(false)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Every entry declares every slot: filled, or not offered in words, for this interface (`agent_slots::INTERFACE`);
    /// ids are unique; each kind's records are scanned once.
    #[test]
    fn every_entry_declares_every_slot_and_says_what_it_lacks() {
        let mut ids = HashSet::new();
        for d in AGENTS {
            assert!(ids.insert(d.id), "{} is declared twice", d.id);
            // Every slot in Slot::ALL's order, each filled or said in words; written for this interface (step 2); its own
            // id, label, look and program.
            if let Err(e) = declares_every_slot(d) {
                panic!("{e}");
            }
        }
        assert_eq!(families().count(), 5);
        assert!(by_id("codex").is_some_and(|d| d.kind.key() == "codex"));
        // zed-threads removed before 0.1.0: no read-only sources ship.
        assert!(SOURCES.is_empty());
        assert!(source("zed").is_none() && source("codex").is_none() && source_apps().is_empty());
        assert!(read_only_sources().is_empty());
        // A kind no entry declares any more (a removed agent): no entry, never a panic.
        assert!(of_kind(AgentKind::read("gone")).is_none());
    }

    /// Fork a chat: Claude and Codex natively (each open at once), our
    /// harness's two by a copy of their saved record; Antigravity offers no `session/fork`, so Fork shows
    /// dimmed with its words; Settings says how.
    #[test]
    fn every_agent_forks_and_says_how() {
        let forks: Vec<(&str, Option<bool>)> = AGENTS.iter().map(|d| (d.id, d.fork.as_ref().map(|f| f.then_load))).collect();
        assert_eq!(forks, vec![("harness/builder", Some(false)), ("harness/agent1", Some(false)), ("codex", Some(false)), ("claude", Some(false)), ("antigravity", None), ("opencode", None)]);
        for d in AGENTS {
            let l = contract(d).into_iter().find(|l| l.slot == "fork").unwrap();
            assert!(l.offered == d.fork.is_some() && l.says.contains("fork"), "{}: {}", d.id, l.says);
        }
    }

    /// Rewind a chat: Claude and Codex by the id of the message before (their adapters' fork
    /// point), our harness's two by the turns before; Settings says how.
    #[test]
    fn every_agent_rewinds_and_says_how() {
        let r: Vec<(&str, Option<RewindPoint>)> = AGENTS.iter().map(|d| (d.id, d.rewind.as_ref().map(|r| r.point))).collect();
        assert_eq!(r, vec![
            ("harness/builder", Some(RewindPoint::TurnsBefore)),
            ("harness/agent1", Some(RewindPoint::TurnsBefore)),
            ("codex", Some(RewindPoint::LastMessageBefore)),
            ("claude", Some(RewindPoint::LastMessageBefore)),
            ("antigravity", None),
            ("opencode", None),
        ]);
        for d in AGENTS {
            let l = contract(d).into_iter().find(|l| l.slot == "rewind").unwrap();
            assert!(l.offered == d.rewind.is_some() && l.says.contains("rewind"), "{}: {}", d.id, l.says);
        }
    }

    /// Every agent is captured by this app (the only sender), labelled with its agent;
    /// the labels are the ones the store already holds conversations under.
    #[test]
    fn every_agent_is_captured_with_its_label() {
        let routes: Vec<(&str, &str, Option<&str>)> = AGENTS.iter().map(|d| (d.id, d.memory.route(), d.memory.label())).collect();
        assert_eq!(routes, vec![
            ("harness/builder", "this app", Some("pioneer")),
            ("harness/agent1", "this app", Some("pioneer")),
            ("codex", "this app", Some("codex")),
            ("claude", "this app", Some("claude-code")),
            ("antigravity", "this app", Some("pioneer")),
            ("opencode", "this app", Some("pioneer")),
        ]);
    }

    /// `agents-declare-route-and-label` (B3, B19): each entry declares its route and its label, and with the flag on the
    /// Gateway's route for every agent is the one it worked out from the entry's shape before; only Antigravity's label
    /// is its own name (which uses only where memory's client takes it), and our harness's stays `pioneer` because
    /// it says so, not because of the `/` in its id.
    #[test]
    fn every_entry_declares_its_route_and_label() {
        use crate::memory::{capture_of, open_name};
        let declared: Vec<(&str, Option<Capture>)> = AGENTS.iter().map(|d| (d.id, d.memory_keys.capture)).collect();
        assert_eq!(declared, vec![
            ("harness/builder", Some(Capture::Record { label: "pioneer", called: "harness chat" })),
            ("harness/agent1", Some(Capture::Record { label: "pioneer", called: "harness chat" })),
            ("codex", Some(Capture::OwnFiles { label: "codex" })),
            ("claude", Some(Capture::OwnFiles { label: "claude-code" })),
            ("antigravity", Some(Capture::Record { label: "antigravity", called: "Antigravity chat" })),
            ("opencode", Some(Capture::Record { label: "opencode", called: "OpenCode chat" })),
        ]);
        for d in AGENTS {
            let (on, off) = (capture_of(true, d), capture_of(false, d));
            assert_eq!(on.map(|c| c.from_record()), off.map(|c| c.from_record()), "{}: the same route on and off", d.id);
            if let Some(Capture::OwnFiles { label }) = on {
                assert_eq!(off, Some(Capture::OwnFiles { label }), "{}: the same label for its own files", d.id);
            }
            // A chat sent from this app's record: the name its spool post goes under where the client takes agents'
            // names, the same on and off. (An agent memory reads the own files of has no spool post; off, its id still
            // read as a name, `claude`; on, it declares none.)
            if on.is_some_and(|c| c.from_record()) {
                assert_eq!(open_name(true, d.id), open_name(false, d.id), "{}", d.id);
            } else {
                assert_eq!(open_name(true, d.id), None, "{}", d.id);
            }
        }
        assert_eq!(open_name(true, "antigravity"), Some("antigravity"));
        assert_eq!(open_name(true, "opencode"), Some("opencode"));
        assert_eq!(open_name(true, "harness/builder"), None);
        // An agent no entry has (a removed one's chats): on, no name of its own; BASE declares none: not captured.
        assert_eq!(open_name(true, "gone"), None);
        assert_eq!(capture_of(true, &AgentDef::BASE), None);
        assert_eq!(capture_of(false, &AgentDef::BASE), None);
        // Memory's report words: each chat's own with the flag on; off, the first entry's for all, as before.
        let c = wire::MemoryCaughtUp { pieces: 3, caught_up: 3, ..Default::default() };
        assert!(crate::memory::caught_up_lines(&c, "s", true).contains("  3 pieces (Claude and Codex conversations on disk, their sub-agents and side files, harness chats and Antigravity chats and OpenCode chats): 3 in, 0 not\n"));
    }

    /// Step 6 (`agent-slots-branches`): every place the Gateway named an agent is answered by the entries, with the
    /// same answer as before, word for word (the words below are what the Gateway's own code said until step 6).
    #[test]
    fn the_entries_answer_what_the_gateway_named() {
        use std::path::Path;
        // AH-H17: each agent's own folder, by its variable, else under $HOME.
        let h = Home::with_vars(&AGENTS, |k| (k == "HOME").then(|| PathBuf::from("/h")));
        assert_eq!(h.folders, vec![("CODEX_HOME", PathBuf::from("/h/.codex")), ("CLAUDE_CONFIG_DIR", PathBuf::from("/h/.claude"))]);
        // AH-H22: a harness chat's store id; every other chat goes under its own id.
        let ids: Vec<(&str, Option<String>)> = AGENTS.iter().map(|d| (d.id, d.memory_keys.store_id.map(|f| f(d.id, "3f2a")))).collect();
        assert_eq!(ids, vec![
            ("harness/builder", Some("builder__chat-3f2a".into())),
            ("harness/agent1", Some("agent1__chat-3f2a".into())),
            ("codex", None),
            ("claude", None),
            ("antigravity", None),
            ("opencode", None),
        ]);
        // Whether a steer takes attachments: Claude's and Codex's.
        let steer: Vec<&str> = AGENTS.iter().filter(|d| d.steer_attachments).map(|d| d.id).collect();
        assert_eq!(steer, ["codex", "claude"]);
        // Our harness left out without --dev; its settings and their words.
        let from: Vec<&str> = AGENTS.iter().filter(|d| d.checkout.is_some()).map(|d| d.id).collect();
        assert_eq!(from, ["harness/builder", "harness/agent1"]);
        let c = by_id("harness/builder").unwrap().checkout.unwrap();
        assert_eq!((c.settings, c.settings_say.replace("{id}", "builder"), crate::confirm::service_words(&Value::Null, c.unset)), ("harness.agents.", "Our harness's agent builder".into(), "not set (harness.toml's)".into()));
        assert_eq!(checkout_line(false, Path::new("")).as_deref(), Some("native harness: off (no --dev): builder and agent1 are not offered"));
        assert_eq!(checkout_line(true, Path::new("")).as_deref(), Some("native harness: on (--dev; checkout none configured)"));
        assert_eq!(checkout_line(true, Path::new("/r")).as_deref(), Some("native harness: on (--dev; checkout /r)"));
        // The `_meta.harness` extension; Claude Code's own copies; Codex's pages and its "in use" words.
        assert_eq!(AGENTS.iter().filter_map(|d| d.permission_meta).collect::<Vec<_>>(), ["harness", "harness"]);
        assert_eq!(crate::branches::made_by(Path::new("/r/.claude/worktrees/x")).as_deref(), Some("Claude Code"));
        assert_eq!(crate::branches::made_by(Path::new("/r/x")), None);
        assert_eq!(AGENTS.iter().filter_map(|d| d.quirks.pages).collect::<Vec<_>>(), [".codex/visualizations"]);
        assert_eq!(crate::vis::shower(&crate::vis::Shows::of(by_id("codex"))), "Codex");
        let in_use: Vec<(&str, &[&str])> = AGENTS.iter().filter_map(|d| d.in_use).map(|u| (u.app, u.says)).collect();
        assert_eq!(in_use, vec![("another Codex app", &["thread_active_writer", "in use by another Codex"][..])]);
        // Revoke's words: whose kept answer, by its id.
        assert_eq!(rules_owner("claude:/f:allow:x").map(|d| d.look.name), Some("Claude"));
        assert_eq!(rules_owner("codex:/r:x").map(|d| d.look.name), Some("Codex"));
        assert!(rules_owner("r1").is_none());
        // A harness talk's Recent row while it runs; any other agent's says "Live in …".
        let mut f = crate::machine::Found {
            id: "run:1".into(), kind: AgentKind::of("harness"), source: "harness-cli", title: String::new(), cwd: PathBuf::from("/"), updated: 0,
            resumable: false, note: None, open_elsewhere: true, elsewhere: Some("the terminal".into()), path: None, terminal: None, ran_in: None,
        };
        assert_eq!(crate::machine::row(&f).note.as_deref(), Some("running in the terminal; its record appears here when it ends"));
        f.source = "codex";
        f.elsewhere = Some("Codex".into());
        assert_eq!(crate::machine::row(&f).note.as_deref(), Some("Live in Codex — Start here once it lets go"));
        // Memory's words for what it checks and for a chat this app sends.
        let c = wire::MemoryCaughtUp { pieces: 3, caught_up: 3, ..Default::default() };
        assert!(crate::memory::caught_up_lines(&c, "s", false).contains("  3 pieces (Claude and Codex conversations on disk, their sub-agents and side files, harness chats): 3 in, 0 not\n"));
        let called: Vec<&str> = AGENTS.iter().map(|d| d.memory_keys.called).collect();
        assert_eq!(called, ["harness chat", "harness chat", "", "", "harness chat", "harness chat"]);
    }

    #[test]
    fn kill_process_group_refuses_unsafe_pids() {
        assert!(!kill_process_group(0));
        assert!(!kill_process_group(1));
        assert!(!kill_process_group(u32::MAX));
        assert!(!kill_process_group((i32::MAX as u32) + 1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_process_group_terminates_child_and_grandchild_without_hitting_caller() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let mut cmd = Command::new("/bin/sh");
        cmd.process_group(0)
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn test process group");
        let stdout = child.stdout.take().expect("child stdout");
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).expect("read grandchild pid");
        let grandchild_pid: i32 = line.trim().parse().expect("parse grandchild pid");
        assert!(grandchild_pid > 1, "unexpected grandchild pid: {grandchild_pid}");
        // SAFETY: signal 0 checks process existence without delivering a signal.
        assert_eq!(unsafe { libc::kill(grandchild_pid, 0) }, 0, "grandchild should be alive before killpg");

        assert!(kill_process_group(child.id()), "kill_process_group should succeed for live child group");
        let status = child.wait().expect("reap child");
        assert!(!status.success(), "child should have been killed by SIGKILL");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut grandchild_dead = false;
        while Instant::now() < deadline {
            // SAFETY: signal 0 checks process existence without delivering a signal.
            if unsafe { libc::kill(grandchild_pid, 0) } != 0 {
                grandchild_dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(grandchild_dead, "grandchild {grandchild_pid} should be dead after kill_process_group");
    }

    #[test]
    fn host_sources_never_shell_out_to_bare_kill_command() {
        const NEEDLE: &str = concat!("Command::new(", "\"kill\"", ")");

        fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read host/src dir").flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&src_root, &mut files);
        assert!(!files.is_empty());

        for path in files {
            let rel = path.strip_prefix(&src_root).unwrap().to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read rust source");
            if !text.contains(NEEDLE) {
                continue;
            }
            assert_eq!(
                rel,
                "agent/mod.rs",
                "unexpected Command::new(\"kill\") in host/src/{rel}; use agent::kill_process_group instead"
            );
            // In `agent/mod.rs`, any non-Linux fallback MUST sit behind `#[cfg(all(unix, not(target_os = "linux")))]`
            // and MUST pass `"--"` before the negative process-group argument.
            assert!(
                text.contains(r#"#[cfg(all(unix, not(target_os = "linux")))]"#),
                "non-Linux fallback in agent/mod.rs must never compile on Linux"
            );
            for (idx, line) in text.lines().enumerate() {
                if line.contains(NEEDLE) {
                    let window: String = text.lines().skip(idx).take(3).collect::<Vec<_>>().join(" ");
                    assert!(
                        window.contains("\"--\""),
                        "kill fallback at agent/mod.rs:{} must pass \"--\" before -pgid: {window}",
                        idx + 1
                    );
                }
            }
        }
    }
}
