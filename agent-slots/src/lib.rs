//! The interface between the Gateway and the agents (the crate split, step 1 of "Agent readers: the existing slots
//! made general"): each agent's entry ([`AgentDef`]) and its slots, [`Slot::ALL`] in the order Settings shows them,
//! [`contract`], and the small readers more than one agent uses. Moved unchanged from the Gateway's `agent/mod.rs`;
//! the Gateway puts the list of agents together (`host::agent::AGENTS`) and is the only caller of the slots.
//!
//! Every agent crate depends on this crate only (it passes on [`types`], the plain types the entries share with the
//! page's messages), never on another agent crate or on the Gateway (`checks/agent_crates.py`, run by `cargo test`).
//!
//! The edge's checks (step 2, Plugin principles 2 and 4): the interface carries one version, [`INTERFACE`], which each
//! agent crate declares with [`built_for!`] and its entry repeats; [`AgentDef::BASE`] fills every optional slot empty,
//! so a new optional slot edits no agent; and the behaviour suite (`behaviour`, the `suite` feature) is run by each
//! agent crate on its own sample files.
//!
//! Step 5 (`agent-slots-general`, interface 2): the history, sub-agent and elsewhere slots answer-shaped beside
//! today's: a chat's history opened at a point and followed as a stream of events ([`history`]), a sub-agent answered
//! whole ([`history::Child`]), running elsewhere with its format check ([`ElsewhereSlot::checked`]). Today's fields stay
//! until the flag's feature is taken for everyone; the Gateway chooses between them in one place.
//!
//! Step 6 (`agent-slots-branches`, interface 3): what the Gateway still asked by agent is the entry's. Each agent's
//! own folder ([`AgentDef::records`], read through [`Home::dir`]; AH-H17), the apps that run its chats (its readers'
//! own words to [`machine::app_label`]; AH-H16), memory's lock key and store id ([`AgentDef::memory_keys`]; AH-H21,
//! AH-H22), and the rest the name check found ([`AgentDef::steer_attachments`], [`AgentDef::checkout`],
//! [`AgentDef::permission_meta`], [`AgentDef::copies`], [`AgentDef::in_use`], [`Quirks::pages`],
//! [`SessionsSlot::running_note`]). With the flag on, the Gateway hands each reader only its own folder
//! ([`Home::only`]).
//!
//! One index per conversation file (`agent-file-index`, still interface 3: a new optional field with a default): each
//! agent's readers ask [`index::FileIndex`], handed to them in [`Home::index`] as the home itself is, for their own
//! folded state of a conversation file ([`AgentDef::fold`]), instead of reading the file; the Gateway owns the store and
//! hands in the pass-through with the flag off.
//!
//! The sweep asks every agent (`memory-sweep-every-agent`, still interface 3: a new optional field with a default):
//! each entry answers which top-level conversations it has, as documents memory's client reads
//! ([`MemoryKeys::conversations`], [`memory`]); the Gateway hands in its spool documents ([`memory::Spools`]) as it hands
//! in the file index.
//!
//! Each agent declares its route and its label (`agents-declare-route-and-label`, interface 4; "Bespoke agent code,
//! reviewed", kind 1, rows B3, B17, B18, B19): how its chats reach memory, the label they go under and what memory's
//! reports call them ([`MemoryKeys::capture`], [`Capture`]), where the Gateway worked them out from the entry's shape
//! (no history slot: sent from its own record; a lock key: memory reads its own files; an id with `/`: `pioneer`; the
//! first entry's words for all). A changed meaning, so the version goes up; the shape the Gateway read before stays
//! until the flag's feature is taken for everyone, and the Gateway chooses between them in one place.
//!
//! Each agent names the folders its start is handed (`agents-get-only-their-folders`, folded into interface 4, which no
//! production release carries; "Bespoke agent code, reviewed", kind 4, row B15): [`StartFolders`] in its entry, and its
//! checkout's option in [`Checkout`]. A changed meaning: the folder [`Launch::argv`] is given, and [`LaunchCtx`]'s, are
//! its own (empty where it names none), no longer one program folder handed to every entry. With the flag off the
//! Gateway hands them as before, in one place.

#[cfg(feature = "suite")]
pub mod behaviour;
pub mod folder;
pub mod guard;
pub mod history;
pub mod index;
pub mod machine;
pub mod memory;
pub mod memory_rows;
pub mod mirror;
pub mod own;
pub mod source;

pub use agent_types as types;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use agent_types::{AgentKind, AgentRule, ModeInfo, SignIn, SlotLine, SubagentAbout};
use serde_json::Value;

use crate::{machine::Found, mirror::Ev};

/// The interface's version (Plugin principles, 4): one number for the whole interface. Reshaping a slot, in its
/// signature or its meaning, bumps it, with the behaviour suite's new cases; an agent crate takes the new number with
/// [`built_for!`] once it passes them.
pub const INTERFACE: u32 = 4;

/// Declares the interface version an agent crate was written for, as `BUILT_FOR` (its entry's `interface`), and
/// fails the build, naming the crate, when it is not this interface's: `agent_slots::built_for!(4);`.
#[macro_export]
macro_rules! built_for {
    ($v:literal) => {
        /// The `agent-slots` interface version this crate's entries were written for.
        pub const BUILT_FOR: u32 = $v;
        const _: () = assert!(
            BUILT_FOR == $crate::INTERFACE,
            concat!(env!("CARGO_PKG_NAME"), " was written for another agent-slots interface: bring it to the current one, then take its number")
        );
    };
}

/// Where the agents keep their records on this machine, as each agent itself reads it: `$HOME`, each agent's own
/// folder as its entry declares it ([`AgentDef::records`], AH-H17, step 6), and the checkout the Gateway is given.
#[derive(Debug, Clone, PartialEq)]
pub struct Home {
    /// `$HOME`.
    pub home: PathBuf,
    /// Each agent's own folder, by the variable that moves it (`$CODEX_HOME`, else `~/.codex`): one per
    /// [`Records::Folder`] of the entries it was made for, in their order.
    pub folders: Vec<(&'static str, PathBuf)>,
    /// The checkout the Gateway is given for an agent that runs from one ([`Records::Checkout`]: our harness's, its
    /// `talks/`), when the caller knows it.
    pub repo: PathBuf,
    /// One index per conversation file (`agent-file-index`): what its readers ask instead of reading a conversation
    /// file. The pass-through (every reader reads as before) unless the Gateway hands in its store.
    pub index: index::Index,
}

impl Home {
    /// From the environment, for the agents `defs`, as each reads it: for an agent on Pioneer's own folder (
    /// behind the `agent-folders` flag), the folder it runs on (`folder::publish`); with the flag off, the process's
    /// own variables only, as before.
    pub fn env(defs: &[&AgentDef]) -> Self {
        Self::with_vars(defs, |k| folder::in_use_var(k).or_else(|| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)))
    }

    /// From the variables `var` answers (an empty or unset one: `None`), for the agents `defs`: each one's own folder
    /// from the variable its entry names, else the folder under `$HOME` its entry names.
    pub fn with_vars(defs: &[&AgentDef], var: impl Fn(&str) -> Option<PathBuf>) -> Self {
        let home = var("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let mut folders: Vec<(&'static str, PathBuf)> = Vec::new();
        for d in defs {
            if let Records::Folder { var: v, under_home } = d.records {
                if !folders.iter().any(|(k, _)| *k == v) {
                    folders.push((v, var(v).unwrap_or_else(|| home.join(under_home))));
                }
            }
        }
        Self { home, folders, repo: PathBuf::new(), index: index::Index::default() }
    }

    pub fn with_repo(mut self, repo: &Path) -> Self {
        self.repo = repo.to_path_buf();
        self
    }

    /// The same, with the folder its variable `var` names set to `dir` (a test's, or a chat's own).
    /// The same, its readers asking `index`.
    pub fn with_index(mut self, index: index::Index) -> Self {
        self.index = index;
        self
    }

    pub fn with_dir(mut self, var: &'static str, dir: &Path) -> Self {
        match self.folders.iter_mut().find(|(k, _)| *k == var) {
            Some((_, d)) => *d = dir.to_path_buf(),
            None => self.folders.push((var, dir.to_path_buf())),
        }
        self
    }

    /// The agent's own folder, by the variable its entry names (`None`: this home was not made for it).
    pub fn dir(&self, var: &str) -> Option<&Path> {
        self.folders.iter().find(|(k, _)| *k == var).map(|(_, d)| d.as_path())
    }

    /// Only what `def`'s readers may read (Plugin principles 3; audit, 4; step 6, `agent-slots-branches`): its own
    /// folder, or the checkout for one that runs from it; nothing of another agent's, nor the rest of `$HOME`.
    pub fn only(&self, def: &AgentDef) -> Self {
        let folders = match def.records {
            Records::Folder { var, .. } => self.folders.iter().filter(|(k, _)| *k == var).cloned().collect(),
            _ => Vec::new(),
        };
        let repo = if def.records == Records::Checkout { self.repo.clone() } else { PathBuf::new() };
        Self { home: PathBuf::new(), folders, repo, index: self.index.clone() }
    }
}

/// Where an agent keeps the records its readers read (AH-H17, step 6): the entry's own, beside [`AgentDef::folder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Records {
    /// None its readers read.
    None,
    /// A folder of its install: the variable that moves it (`CODEX_HOME`), else this folder under `$HOME`
    /// (`.codex`).
    Folder { var: &'static str, under_home: &'static str },
    /// The checkout the Gateway is given for it ([`Home::repo`]).
    Checkout,
}

/// The contract's slots, in the order Settings shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Start,
    State,
    Quirks,
    Steering,
    Media,
    Sessions,
    History,
    Subagents,
    Elsewhere,
    Rules,
    Memory,
    Fork,
    Rewind,
    Look,
}

impl Slot {
    pub const ALL: [Slot; 14] = [
        Slot::Start, Slot::State, Slot::Sessions, Slot::History, Slot::Fork, Slot::Rewind, Slot::Subagents, Slot::Elsewhere, Slot::Steering,
        Slot::Media, Slot::Rules, Slot::Memory, Slot::Quirks, Slot::Look,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Slot::Start => "start",
            Slot::State => "state",
            Slot::Quirks => "quirks",
            Slot::Steering => "steering",
            Slot::Media => "media",
            Slot::Sessions => "sessions",
            Slot::History => "history",
            Slot::Subagents => "subagents",
            Slot::Elsewhere => "elsewhere",
            Slot::Rules => "rules",
            Slot::Memory => "memory",
            Slot::Fork => "fork",
            Slot::Rewind => "rewind",
            Slot::Look => "look",
        }
    }

    /// How long one call of this slot may take before the guard counts it a fault (step 4, Plugin principles 3: each
    /// slot's limit declared with the slot). Past conversations read every chat's records, from copies, so they take
    /// longest; the rest read one record or the machine's processes.
    pub const fn limit(self) -> std::time::Duration {
        std::time::Duration::from_secs(match self {
            Slot::Sessions => 30,
            Slot::History => 10,
            _ => 5,
        })
    }

    /// How long a history stream may stay quiet once it has caught up before the guard closes it, to be opened again
    /// from where it stopped (step 5; audit, 1). Each of its items is bounded by [`Slot::limit`].
    pub const IDLE: std::time::Duration = std::time::Duration::from_secs(30);

    /// What the line is called in Settings.
    pub fn name(self) -> &'static str {
        match self {
            Slot::Start => "Starts",
            Slot::State => "Signed in",
            Slot::Quirks => "On the wire",
            Slot::Steering => "Mid-turn messages",
            Slot::Media => "Message box",
            Slot::Sessions => "Past conversations",
            Slot::History => "Reading without starting",
            Slot::Subagents => "Sub-agents",
            Slot::Elsewhere => "Running elsewhere",
            Slot::Rules => "Always answers",
            Slot::Memory => "Memory",
            Slot::Fork => "Fork a chat",
            Slot::Rewind => "Rewind a chat",
            Slot::Look => "Shown as",
        }
    }
}

/// A capability offered or not, with the words the app shows either way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Offered {
    Yes(&'static str),
    No(&'static str),
}

/// What the host gives the program when it starts it for a folder (an agent that takes its start
/// mode as an argument: our harness).
pub struct LaunchCtx<'a> {
    pub folder: &'a str,
    pub mode: String,
    pub review_dir: &'a Path,
    pub session_dir: &'a Path,
}

#[derive(Clone, Copy)]
pub struct Launch {
    /// The program and its arguments, given its program's folder ([`StartFolders::program`]; with
    /// `agents-get-only-their-folders` off, the one program folder any entry names, handed to every entry as before; on,
    /// its own, empty when it names none).
    pub argv: fn(&Path) -> Vec<String>,
    /// Arguments for the folder it starts in; `None`: its start mode is set after `session/new`. [`LaunchCtx`]'s folders
    /// are the ones its entry names ([`StartFolders`]; with the flag on, empty where it names none).
    pub per_folder: Option<fn(&LaunchCtx) -> Vec<String>>,
    /// Where it comes from and its version (Settings, About).
    pub source: fn() -> String,
}

/// The folders its start is handed, each named by its entry (B15, "Bespoke agent code, reviewed", kind 4; part of
/// interface 4): the Gateway finds each one ([`StartFolders::find`]) and, with `agents-get-only-their-folders` on, hands
/// it to this agent alone. [`StartFolders::NONE`] ([`AgentDef::BASE`]): it asks for none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartFolders {
    /// Its program's folder: this name in the app's own folder (a release's root, or the working tree it was built
    /// from), handed to [`Launch::argv`].
    pub program: Option<&'static str>,
    /// Its own sessions folder: this name in the instance's state folder, handed as [`LaunchCtx::session_dir`].
    pub sessions: Option<&'static str>,
    /// The Gateway's folder of review snapshots, handed as [`LaunchCtx::review_dir`]: it keeps there what each file was
    /// before it first changed it ([`AgentDef::reviews`]).
    pub review: bool,
}

impl StartFolders {
    /// It asks for no folder.
    pub const NONE: StartFolders = StartFolders { program: None, sessions: None, review: false };

    /// The folders it names, found where the Gateway keeps them: each one it asks for, and nothing else.
    pub fn find(&self, at: &FoldersAt) -> GivenFolders {
        GivenFolders {
            program: self.program.map(|p| at.app.join(p)),
            sessions: self.sessions.map(|s| at.state.join(s)),
            review: self.review.then(|| at.review.clone()),
        }
    }
}

/// Where the Gateway keeps the folders an entry may name ([`StartFolders`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FoldersAt {
    /// The app's own folder (a release's root, or the working tree).
    pub app: PathBuf,
    /// This instance's state folder.
    pub state: PathBuf,
    /// The Gateway's folder of review snapshots.
    pub review: PathBuf,
}

/// The folders found for one agent's start ([`StartFolders::find`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GivenFolders {
    pub program: Option<PathBuf>,
    pub sessions: Option<PathBuf>,
    pub review: Option<PathBuf>,
}

impl GivenFolders {
    /// Its program's folder, for [`Launch::argv`] (empty when none is given).
    pub fn program(&self) -> &Path {
        self.program.as_deref().unwrap_or(Path::new(""))
    }

    /// Its sessions folder, for [`LaunchCtx::session_dir`] (empty when none is given).
    pub fn sessions(&self) -> &Path {
        self.sessions.as_deref().unwrap_or(Path::new(""))
    }

    /// The review folder, for [`LaunchCtx::review_dir`] (empty when none is given).
    pub fn review(&self) -> &Path {
        self.review.as_deref().unwrap_or(Path::new(""))
    }
}

/// How a running turn is told something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerRoute {
    /// ACP's steering extension, `_session/steering`, where the agent advertises it in `initialize`'s
    /// `_meta.steering.supported` (our harness and both adapters).
    Extension,
    /// Plain ACP: another `session/prompt` while the turn runs steers that turn instead of starting a new
    /// one (Antigravity's docs). The turn ends when its prompts have all been answered.
    Prompt,
}

/// How the standing instruction (standing.rs) reaches its sessions: a value of its entry, read by the shared
/// opening code; whichever route, it is sent only where the agent advertises that route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionRoute {
    /// ACP's own `systemPrompt` (append), where it advertises `sessionCapabilities.systemPrompt` (both adapters,
    /// our harness).
    Standard,
    /// Its own `_meta.<key>.systemPrompt = { "append": <text> }`, where its `initialize` advertises
    /// `agentCapabilities._meta.<key>.systemPrompt`: an agent that takes the standard field without applying it
    /// (Antigravity CLI 1.5.17, measured with real turns).
    Meta(&'static str),
}

/// How a person signs in to it, for an agent whose sign-in can't be seen before it starts: told when it answers
/// a start with "Authentication required" (-32000), and shown in Settings and the agent list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignsIn {
    /// What the login is ("Google login").
    pub what: &'static str,
    /// Its own command, run by the person in a terminal.
    pub how: &'static str,
    /// Optional environment variables to retry with once if an initial sign-in probe fails
    /// with "Authentication required" (-32000), and to latch onto subsequent launches when
    /// that retry succeeds (for headless/SSH file-token fallback without affecting desktop keyrings).
    pub retry_env: &'static [(&'static str, &'static str)],
}

/// What the host adjusts for it. Since turn 111 nothing for Claude and Codex: the Editor talks to their
/// adapters as a plain ACP client and takes what the protocol sends.
#[derive(Clone, Copy)]
pub struct Quirks {
    pub says: &'static str,
    /// It names pages for the Editor to show beside the chat ("show this page"), so its replies' page
    /// references are chips and a turn's pages open once (the page reads it from the entry, step 3).
    pub shows_pages: bool,
    /// Where under `$HOME` it keeps the pages it makes, shown though hidden (`.codex/visualizations`; step 6, moved
    /// from the Gateway's `vis.rs`); `None`: only pages in the chat's folder or on the allowed list.
    pub pages: Option<&'static str>,
    /// Whether permission approvals for this agent are subject to a bounded MCP tool timeout.
    pub mcp_bounded_approval: bool,
}

/// What the message box may send it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Media {
    pub images: bool,
    pub files: bool,
    /// A file's bytes (an embedded blob); without it, files go as links.
    pub blobs: bool,
    /// The most it takes of one image, in base64 characters (`None`: no limit of its own); the message box refuses a
    /// bigger one (the page reads it from the entry, step 3).
    pub image_limit: Option<usize>,
    pub says: &'static str,
}

/// One agent's past conversations, kept between scans (a per-file cache, or a database's stamp).
#[derive(Default)]
pub struct SourceCache {
    pub files: HashMap<PathBuf, ((u64, i64), Option<Found>)>,
    pub stamp: Option<(i64, i64)>,
    pub rows: Vec<Found>,
    /// Files whose row was read without the index (`agent-file-index` on, the file not indexed yet): asked again at
    /// the next scan though unchanged. Always empty with the flag off.
    pub pending: HashSet<PathBuf>,
}

#[derive(Clone, Copy)]
pub struct SessionsSlot {
    /// Recent's source key for its rows (`claude-code`, `codex`, `harness-cli`).
    pub source: &'static str,
    /// What its conversations are called in Recent and Open… ("Claude Code", "Codex", "harness").
    pub label: &'static str,
    /// Its conversations on this machine, from its own records (`scratch`: where copies go).
    pub scan: fn(&Home, &mut SourceCache, &Path) -> Vec<Found>,
    /// One that can't be continued here, as numbered events (a talk record).
    pub read_only: Option<fn(&Found) -> Vec<agent_types::HistoryEvent>>,
    /// The same events from the record's text, handed in (C10, `agent-file-index`: the Gateway keeps what it read of the
    /// record and reads only what was appended). `None`: `read_only` reads it each time. The same events as
    /// `read_only` for the same bytes.
    pub read_only_text: Option<fn(&Found, &str) -> Vec<agent_types::HistoryEvent>>,
    /// A conversation can be brought in and continued here (`session/load`).
    pub bring_in: bool,
    pub says: &'static str,
    /// What its Recent row says while another app runs it, `{app}` the app (step 6, moved from the Gateway's
    /// `machine.rs`); `None`: "Live in {app}" as for every agent.
    pub running_note: Option<&'static str>,
}

#[derive(Clone, Copy)]
pub struct HistorySlot {
    /// Its own file for a conversation (`found`: its Recent row, when its index names the file). Also the file memory's
    /// client is given, whose send lock its entry keys ([`AgentDef::memory_keys`], step 6); an entry with a history slot
    /// keeps a file of its own, one without does not (memory's sweep reads it so).
    pub file: fn(&Home, &str, Option<&Found>) -> Option<PathBuf>,
    /// Whether the file is found through Recent's index (`found` is then needed).
    pub needs_index: bool,
    /// One line of the file into the events the thread draws (`side`: keep side-conversation lines).
    pub line: fn(&Value, bool, &mut bool, &mut Vec<Ev>),
    pub says: &'static str,
    /// Step 5, answer-shaped: where a conversation's history is, opened at a point (`found` as for `file`; `None`: it
    /// has none to read yet).
    pub open: fn(&Home, &str, Option<&Found>, history::From) -> Option<history::HistoryAt>,
    /// Step 5: its history from a place, as a stream of its records' events, with its format check.
    pub follow: fn(history::HistoryAt) -> history::Stream,
}

#[derive(Clone, Copy)]
pub struct SubagentSlot {
    /// A finished sub-agent's own file, by the parent's id and the sub-agent's.
    pub file: fn(&Home, &str, &str) -> Option<PathBuf>,
    /// Its title and task from the parent's entry.
    pub about: fn(&Home, &str, &str) -> Option<SubagentAbout>,
    /// The one name it has however the agent named it, so it is listed once.
    pub key: Option<fn(&Home, &str, &str) -> Option<String>>,
    pub says: &'static str,
    /// Step 5, answer-shaped: a sub-agent of the parent by any of its names, whole (its key, title and task, and where
    /// its events start); `None`: no record of it.
    pub child: fn(&Home, &str, &str) -> Option<history::Child>,
    /// Step 5: a sub-agent's events from a place, as a stream, with its format check.
    pub follow: fn(history::HistoryAt) -> history::Stream,
}

/// Fork a chat: a new conversation with the same history, the original untouched. Every
/// agent is asked with ACP's `session/fork`; how it forks is its own (natively, or for our harness by
/// a copy of its saved record in harness-acp).
#[derive(Clone, Copy)]
pub struct ForkSlot {
    /// Its answer is only the new id and the session is not open yet: the host opens it with
    /// `session/load` (no agent today: Claude's adapter opens its fork itself since 0.106.0, measured). Otherwise
    /// the fork is open when it answers.
    pub then_load: bool,
    pub says: &'static str,
}

/// What the app says of an agent that can't fork, where Fork shows dimmed.
pub const CANT_FORK: &str = "this agent can't fork a chat";

/// Rewind a chat: the chat goes on, in place, from one of the person's earlier messages. The
/// agent forks its conversation from just before that message with ACP's `session/fork` and the fork point
/// the Claude and Codex adapters read, `_meta.jetbrains.air.fork` (`version: 1`, `messageId`); how the point
/// is named is the agent's own.
#[derive(Clone, Copy)]
pub struct RewindSlot {
    pub point: RewindPoint,
    pub says: &'static str,
}

/// How an agent names the message its fork ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindPoint {
    /// The `messageId` of its last message before the one rewound to, as its chunks carried it:
    /// claude-agent-acp keeps the conversation up to and including that message (the Agent SDK's
    /// `upToMessageId`), codex-acp the turns up to and including the one holding it (`thread/fork`'s
    /// `lastTurnId`). With nothing before (the first message), the chat goes on in a new session.
    LastMessageBefore,
    /// `turn:<n>`: the turns before it that the agent kept (harness-acp, whose record has no message ids).
    TurnsBefore,
}

/// What the app says of an agent that can't rewind, where Rewind to here shows dimmed.
pub const CANT_REWIND: &str = "this agent can't rewind a chat";

/// A terminal run going now: (pid, folder, the agent, scripted).
pub type Run = (u32, PathBuf, String, bool);

/// What runs elsewhere: its conversations by id → the app; and runs listed on their own.
#[derive(Default, Debug, Clone)]
pub struct Elsewhere {
    pub ids: HashMap<String, String>,
    pub runs: Vec<Run>,
    /// It can't tell this time (it couldn't read the processes or its own records). With `agent-slots-guarded` on the
    /// Gateway then holds every one of its conversations as open elsewhere ([`guard::elsewhere`], step 4): "can't
    /// tell" never counts as free.
    pub cant_tell: bool,
}

#[derive(Clone, Copy)]
pub struct ElsewhereSlot {
    pub probe: fn(&Procs, &Home) -> Elsewhere,
    /// Step 5: the same probe with its format check: a record of a running chat in a shape it does not know makes it
    /// answer "can't tell" ([`Elsewhere::cant_tell`]), which the guard holds closed, never "free".
    pub checked: fn(&Procs, &Home) -> Elsewhere,
    /// A run listed in Recent while it goes.
    pub run_row: Option<fn(&Run, i64) -> Found>,
    pub says: &'static str,
}

/// The machine's processes at one moment, read once for every probe.
#[derive(Default)]
pub struct Procs {
    /// This host and everything it started, which never count as elsewhere.
    pub own: HashSet<u32>,
    /// Every other process: (pid, its command line).
    pub all: Vec<(u32, String)>,
    /// The apps that run agents, as the read-only sources declare them ([`source::SourceDef::apps`]): a part of a command
    /// line and the app it names, asked before an agent's own words ([`machine::app_label`]). The Gateway hands them
    /// in; [`Procs::now`] has none.
    pub apps: Vec<(&'static str, &'static str)>,
}

impl Procs {
    pub fn now() -> Self {
        let own = crate::machine::own_pids();
        let mut all = Vec::new();
        if let Ok(procs) = std::fs::read_dir("/proc") {
            for p in procs.flatten() {
                let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else { continue };
                if own.contains(&pid) {
                    continue;
                }
                all.push((pid, crate::machine::cmdline(pid)));
            }
        }
        Self { own, all, apps: Vec::new() }
    }
}

/// Where its "always" answers live.
#[derive(Clone, Copy)]
pub enum RulesSource {
    /// Kept by this host, per folder (`folders.rs`).
    Host(&'static str, RulesHere),
    /// In the agent's own files: read; revoked there, or "revoke in the agent itself".
    Files {
        read: fn(&Home, &Path) -> Vec<AgentRule>,
        /// Its rule ids start with this (`claude:`, `codex:`).
        prefix: &'static str,
        revoke: Option<fn(&str) -> Result<bool, String>>,
        says: &'static str,
        here: RulesHere,
    },
}

/// How its answers read in a folder's settings: counted from `source` (`host`, `folder`, `machine`),
/// the line with none and with `{n}`, and its marks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulesHere {
    pub source: &'static str,
    pub none: &'static str,
    pub some: &'static str,
    pub every_folder: bool,
    pub shared: bool,
    pub shared_title: &'static str,
}

impl RulesSource {
    pub fn here(&self) -> &RulesHere {
        match self {
            RulesSource::Host(_, h) | RulesSource::Files { here: h, .. } => h,
        }
    }
}

/// Who captures its conversations for the memory (this app, for every
/// agent, to this instance's store, labelled with the agent; `memory.rs`). this app is
/// the only sender: the hooks are removed. `label` is the `dt` client's host for its records, which
/// is the store's source label: `pioneer`, `claude-code`, `codex`. What is sent follows the agent: its
/// own session file when it keeps one (`AgentDef::history`, Claude and Codex), else this app's record
/// of the chat (our harness).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MemoryRoute {
    /// This app.
    Host { says: &'static str, label: &'static str },
    NotYet(&'static str),
}

impl MemoryRoute {
    pub fn label(&self) -> Option<&'static str> {
        match self {
            MemoryRoute::Host { label, .. } => Some(label),
            MemoryRoute::NotYet(_) => None,
        }
    }

    /// The route, as Settings, Memory says it.
    pub fn route(&self) -> &'static str {
        match self {
            MemoryRoute::Host { .. } => "this app",
            MemoryRoute::NotYet(_) => "not yet",
        }
    }
}

/// What memory's sends key on, for an agent whose chats memory reads (AH-H21, AH-H22; step 6, moved from the
/// Gateway's `memory.rs` and `server.rs`).
#[derive(Debug, Clone, Copy)]
pub struct MemoryKeys {
    /// The memory client's hosts its own files are sent under (`claude-code`, and `side` for its side files).
    pub hosts: &'static [&'static str],
    /// One session's lock key from one of its files, the same however the file is named (a sub-agent's or a side
    /// file's is its session's): one sender at a time sends a session. `None`: `<host>:<path>`.
    pub lock: Option<fn(&Path) -> String>,
    /// The same key as `lock`, answered through the home's file index (`agent-file-index`): handed the home, so its
    /// index is there to ask. `None`: `lock`. Byte-identical to `lock` in every case (memory's send lock).
    pub lock_in: Option<fn(&Home, &Path) -> String>,
    /// A chat's id in the store, from its agent's id and the agent's session id, where this app sends the chat from
    /// its own record under an id of its own (our harness's `<agent>__chat-<session>`); `None`: the chat's own id.
    pub store_id: Option<fn(&str, &str) -> String>,
    /// What memory's reports call a chat of it sent from this app's record ("harness chat").
    pub called: &'static str,
    /// Its top-level conversations, as documents memory's client reads (`memory-sweep-every-agent`; [`memory`]): its
    /// own files from a listing of its folder, or the Gateway's spool documents for its chats ([`memory::from_spools`]).
    /// Never a sub-agent's or a side file, the same list on every call, only from its own folder, and no conversation
    /// file opened to answer. `None` ([`MemoryKeys::BASE`]): not swept.
    pub conversations: Option<fn(&Home, &dyn memory::Spools) -> Vec<memory::Conversation>>,
    /// How its chats reach memory and the label they go under, declared (`agents-declare-route-and-label`, interface
    /// 4): nothing about it is worked out from the entry's shape. `None` ([`MemoryKeys::BASE`]): not captured.
    pub capture: Option<Capture>,
}

impl MemoryKeys {
    /// No keys of its own: what an entry starts from (`..MemoryKeys::BASE`), so a key added later is optional.
    pub const BASE: MemoryKeys = MemoryKeys { hosts: &[], lock: None, lock_in: None, store_id: None, called: "", conversations: None, capture: None };
}

/// How an agent's chats reach memory, and the label they go under, as its entry declares it
/// ([`MemoryKeys::capture`]; `agents-declare-route-and-label`, interface 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    /// Memory's client reads the agent's own files (after a turn here, `dt post --from-event` with its file; and the
    /// sweep), under `label` (`claude-code`, `codex`).
    OwnFiles { label: &'static str },
    /// The Gateway sends each chat from its own record, as a spool document under `label`: `pioneer`, or the agent's
    /// own name, which goes only where (`agent-memory-label`) and memory's client take it, else `pioneer`. `called`
    /// is what memory's reports call such a chat ("harness chat").
    Record { label: &'static str, called: &'static str },
}

impl Capture {
    /// The label it declares.
    pub fn label(&self) -> &'static str {
        match self {
            Capture::OwnFiles { label } | Capture::Record { label, .. } => label,
        }
    }

    /// Whether the Gateway sends it from its own record.
    pub fn from_record(&self) -> bool {
        matches!(self, Capture::Record { .. })
    }
}

/// An agent that runs from a checkout the Gateway is given (`--dev` with `--harness-repo`; step 6, moved from the
/// Gateway's `registry.rs`, `machine.rs`, `main.rs`, `settings.rs`, `confirm.rs` and `server.rs`): offered, listed and
/// started only in development.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Checkout {
    /// What it is called in the Gateway's start-up line ("native harness").
    pub called: &'static str,
    /// Its settings, one per agent (`harness.agents.<id>`: the model service it runs on).
    pub settings: &'static str,
    /// What its settings are called in Settings' confirmations, `{id}` the agent ("Our harness's agent {id}").
    pub settings_say: &'static str,
    /// Where they come from when unset ("harness.toml's").
    pub unset: &'static str,
    /// The Gateway's own option that names the checkout (`--harness-repo <dir>`; B15, moved from the Gateway's
    /// `main.rs`).
    pub option: &'static str,
    /// The checkout its build names when the option is not given (`option_env!` of the variable the build sets), if any.
    pub built_in: Option<&'static str>,
    /// The variable its build reads for `built_in` (the one `option_env!` names), so a release step sets or clears it
    /// from the entry, never by name (B16, `release-reads-agent-entries`).
    pub build_var: &'static str,
}

/// Copies of a repository an agent makes itself, by where it keeps them (step 6, moved from the Gateway's
/// `branches.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Copies {
    /// A part of their path (`/.claude/worktrees/`).
    pub under: &'static str,
    /// Who made them, in the words the page shows ("Claude Code").
    pub by: &'static str,
}

/// An agent's own error when another app holds the chat it is asked to open (step 6, moved from the Gateway's
/// `server.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InUse {
    /// Any of these in its error says so.
    pub says: &'static [&'static str],
    /// The app holding it, in the words "Live in …" takes ("another Codex app").
    pub app: &'static str,
}

/// How it is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub name: &'static str,
    /// Its short name in lists and filters ("our harness", "codex").
    pub short: &'static str,
    /// The icon's art in the page (`agent_icon.rs`).
    pub icon: &'static str,
    /// Its colour token (`agent-harness`) and value.
    pub colour: &'static str,
    pub hex: &'static str,
    /// Its icon's drawing: the `d` of one path in a 16×16 box, stroked in the page's background on its `hex` (step 3,
    /// Plugin principles 1). Path data only, never markup: the page checks it and
    /// draws the initial instead if it fails.
    pub path: &'static str,
}

#[derive(Clone, Copy)]
pub struct AgentDef {
    pub id: &'static str,
    /// The interface version it was written for (its crate's `BUILT_FOR`, from [`built_for!`]); the declaration test
    /// holds it to [`INTERFACE`]. [`AgentDef::BASE`] gives 0, so an entry that forgets it fails that test.
    pub interface: u32,
    pub kind: AgentKind,
    pub label: &'static str,
    pub launch: Launch,
    /// The folders its start is handed ([`StartFolders`]; B15, part of interface 4). [`AgentDef::BASE`]: none.
    pub start_folders: StartFolders,
    /// Its modes known before a chat; empty: learned from its chats.
    pub modes: fn() -> Vec<ModeInfo>,
    /// Its models and efforts are learned from its chats, and a new chat takes the app-wide ones.
    pub learns_options: bool,
    /// It keeps snapshots of the files it changes where the host reads them, so a chat of it has Review
    /// changes (our harness only; Claude's and Codex's adapters keep none the host can read).
    pub reviews: bool,
    pub quirks: Quirks,
    pub steering: Offered,
    /// How a running turn is told something, where `steering` is offered.
    pub steer_route: SteerRoute,
    /// How the standing instruction reaches its sessions.
    pub instruction_route: InstructionRoute,
    /// How a person signs in, where `state` can't tell before it starts (`None`: `state`'s words, if any).
    pub signs_in: Option<SignsIn>,
    pub media: Media,
    pub sessions: Option<SessionsSlot>,
    pub history: Option<HistorySlot>,
    pub subagents: Option<SubagentSlot>,
    /// Fork a chat; `None`: Fork shows dimmed with its words.
    pub fork: Option<ForkSlot>,
    /// Rewind a chat, which forks from a message; `None`: Rewind to here shows dimmed.
    pub rewind: Option<RewindSlot>,
    pub elsewhere: Option<ElsewhereSlot>,
    pub rules: RulesSource,
    pub memory: MemoryRoute,
    pub look: Look,
    /// What the app says where a slot is empty.
    pub why_not: &'static [(Slot, &'static str)],
    /// The person's own installed agent: the one its adapter starts (turn 100), or the program itself for an
    /// agent that speaks ACP itself; `None`: it is ours (harness-acp).
    pub own: Option<own::OwnAgent>,
    /// The settings an existing session of it keeps, read from its own record (starting never changes a
    /// session's settings), as one of its adapter's modes; `None`: its adapter keeps them itself.
    pub saved_mode: Option<fn(&Home, &str) -> Saved>,
    /// The model and reasoning effort an existing session of it last ran on, read from its own record ONLY as a
    /// fallback when Pioneer's own session record has neither `chosen` nor `config_options` yet (e.g. an older
    /// imported rollout never run in Pioneer). `None` ([`AgentDef::BASE`]): Pioneer's own record only.
    pub saved_settings: Option<fn(&Home, &str) -> Vec<(AtOpen, String)>>,
    /// How its adapter takes the model (and the reasoning effort) a chat was on when it opens that chat again (AH-H08:
    /// a chat's settings from Pioneer's own record; `reopens-on-its-model`): an adapter that opens an existing session
    /// on its own defaults and takes others only after the open has nothing to restate before the agent has already
    /// spoken on the wrong ones. An optional field, not a slot (no line in Settings › Agents); `None`
    /// ([`AgentDef::BASE`]): the recorded choices are set back after the open, as for every agent before.
    pub model_at_open: Option<ModelAtOpen>,
    /// How it is started on Pioneer's own folder instead of its own install's (behind `agent-folders`);
    /// `None`: it has no folder of an install to move (our harness's, already in this instance's own state).
    pub folder: Option<folder::Move>,
    /// Where it keeps the records its readers read (AH-H17, step 6): its own folder, the checkout, or none.
    pub records: Records,
    /// What memory's sends key on (AH-H21, AH-H22, step 6).
    pub memory_keys: MemoryKeys,
    /// How its conversation files fold into the index (`agent-file-index`): an optional field of its readers, not a
    /// slot of its own (a slot would add a line to Settings › Agents); `None` ([`AgentDef::BASE`]): its readers read
    /// their files as before.
    pub fold: Option<&'static index::Fold>,
    /// A mid-turn message takes the message's images and files with its words (moved from the
    /// Gateway's `server.rs`): its steering takes content blocks as a prompt does.
    pub steer_attachments: bool,
    /// It runs from a checkout the Gateway is given (`None`: it is offered whatever the Gateway's start).
    pub checkout: Option<Checkout>,
    /// The key of its own ACP extension on a permission request's `_meta` (`_meta.<key>`: tool, category, command),
    /// what an "always" answer would cover (step 6, moved from the Gateway's `agents.rs` and the page's `model.rs`).
    pub permission_meta: Option<&'static str>,
    /// Copies of a repository it makes itself (step 6).
    pub copies: Option<Copies>,
    /// Its own error when another app holds a chat (step 6).
    pub in_use: Option<InUse>,
    /// The opening of its older page reference (`<opening>file="x.html"}`, a page in the chat's folder or its folder of
    /// pages), beside [`Quirks:shows_pages`] and [`Quirks:pages`] ("show this page"; B14, moved from `wire`'s
    /// `shows.rs`; part of interface 4). Looked for only in its own chats' replies. `None`
    /// ([`AgentDef::BASE`]): it has none, as an agent that shows no pages.
    pub page_marker: Option<&'static str>,
    /// Its pin: its own crate's `agent.toml` (`include_str!("../agent.toml")`; one `[<id>]` table: its adapter, the
    /// oldest version of the person's own agent it supports, its download link and its development flag), from which
    /// the release's `agents.toml` is generated. `None`: it pins nothing (ours). An entry with an `own` slot whose pin
    /// is missing or does not read is not offered, and Settings › Agents says why ([`AgentDef::pin`]).
    pub pin: Option<&'static str>,
    /// Its reader of its own saved chats, for memory (group 5 of the standard-core plan; the design rule,:
    /// "Read from disk, but make the read come from the agent generalization exception versus DT"): where they are,
    /// every piece, and one piece in memory's one format ([`memory_rows`]). An exception, declared here so the shared
    /// code calls whatever the entry declares and never names an agent. `None` ([`AgentDef::BASE`]): it has none
    /// (its chats reach memory from the Gateway's own record).
    pub history_reader: Option<&'static memory_rows::HistoryReader>,
    /// Its changes the owner sees, each behind a development flag of its own entry's (the route,: [`Change`]).
    /// Applied once, when the Gateway loads its list (`agents::load`), never asked per call. Empty
    /// ([`AgentDef::BASE`]): none.
    pub changes: &'static [Change],
    /// Authoritative OS-sandbox runtime footprint declared by this agent (`acp-clean-core`): used identically in
    /// isolated Test and normal Production launches via `host::sandbox::resolve_agent_footprint`.
    pub footprint: RuntimeFootprint,
    /// Optional declarative pre-tool security hook config:
    /// when present, Gateway installs its tamper-resistant `--pre-tool-guard` hook into the agent's
    /// read-only config dir before launch and activates it via `env_var=1` (zero hardcoded agent names).
    pub pre_tool_hook: Option<PreToolHook>,
    /// Declarative launch argv from a Pure TOML manifest (`agents/manifests/*.toml` or `~/.pioneer/agents/*.toml`).
    /// When `Some`, supersedes `launch.argv` so adding a new ACP agent requires zero Rust code.
    pub argv_static: Option<&'static [&'static str]>,
    /// Declarative human-readable source description from a Pure TOML manifest (supersedes `launch.source`).
    pub source_static: Option<&'static str>,
    /// Declarative ACP protocol preference (`"v1"`, `"v2"`, or `"auto"`).
    pub acp_protocol: &'static str,
    /// Optional tool name (e.g. `"invoke_subagent"`) that bridges tool-based sub-agents into Pioneer's sub-agent rail.
    pub subagent_tool: Option<&'static str>,
}

/// Authoritative OS-sandbox runtime footprint declared by each agent (`acp-clean-core`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeFootprint {
    /// Paths relative to `$HOME` that this agent reads and writes in normal (non-isolated) mode.
    pub home_rw: &'static [&'static str],
    /// Paths relative to `$HOME` that remain kernel read-only in normal (non-isolated) mode
    /// (e.g. `.gemini/config`, `.gemini/settings.json`), preventing an agent from mutating its own security hooks.
    pub home_ro: &'static [&'static str],
    /// Paths relative to `isolated_dir` that this agent reads and writes in isolated mode.
    /// When empty (and `isolated_ro` is empty), the entire `isolated_dir` is granted RW.
    pub isolated_rw: &'static [&'static str],
    /// Paths relative to `isolated_dir` that remain kernel read-only in isolated mode (e.g. `gemini/config`).
    pub isolated_ro: &'static [&'static str],
    /// Optional env var that relocates this agent's config/state directory (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`).
    pub env_override: Option<&'static str>,
    /// Shared read-only paths relative to `$HOME` needed in BOTH isolated Test and normal Production modes
    /// (e.g. `.agents`, `.config/dt`). Never includes secret roots.
    pub shared_ro: &'static [&'static str],
    /// Relative templates under `$HOME` containing `{session_id}` that hold this session's own scratch/artifacts.
    pub session_scratch_home: &'static [&'static str],
    /// Relative templates under the isolated agent folder (`isolated_dir`) containing `{session_id}`.
    pub session_scratch_isolated: &'static [&'static str],
    /// Relative subpath prefixes inside each resolved scratch root that remain protected (e.g. `.system_generated`).
    pub session_scratch_exclude: &'static [&'static str],
}

impl RuntimeFootprint {
    pub const EMPTY: Self = Self {
        home_rw: &[],
        home_ro: &[],
        isolated_rw: &[],
        isolated_ro: &[],
        env_override: None,
        shared_ro: &[],
        session_scratch_home: &[],
        session_scratch_isolated: &[],
        session_scratch_exclude: &[],
    };

    pub const fn is_empty(&self) -> bool {
        self.home_rw.is_empty()
            && self.home_ro.is_empty()
            && self.isolated_rw.is_empty()
            && self.isolated_ro.is_empty()
            && self.env_override.is_none()
            && self.shared_ro.is_empty()
    }
}

/// Declarative pre-tool security hook specification from an agent manifest (`[pre_tool_hook]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreToolHook {
    /// Hook file format identifier (e.g. `"gemini-hooks-json"`).
    pub format: &'static str,
    /// Path relative to `$HOME` in normal (non-isolated) mode (e.g. `".gemini/config/hooks.json"`).
    pub config_rel_home: &'static str,
    /// Path relative to `isolated_dir` in isolated mode (e.g. `"gemini/config/hooks.json"`).
    pub config_rel_isolated: &'static str,
    /// Tool matcher pattern (e.g. `"*"`).
    pub matcher: &'static str,
    /// Env var set to `"1"` on Pioneer-launched agent processes so standalone CLI runs are unaffected.
    pub env_var: &'static str,
}

/// One change to an entry that the owner sees, behind its own development flag, off by default (the development
/// protocol's rule 8; the route, pioneer-core: an agent's difference stays in its own entry, and each visible
/// change has its own flag). The entry gives the part two values: as now (its own field) and with the change
/// (`apply`). The flag is declared in the entry's own `agent.toml` (`changes`, beside the `flag` the whole entry is
/// behind) and named for what he sees; the shared code picks the value once, when the list is loaded (`agents::load`),
/// at that one seam. Retired on the user's choice: the entry keeps the changed value, the old one and this change are deleted.
#[derive(Clone, Copy)]
pub struct Change {
    /// The flag, as its `agent.toml` declares it.
    pub flag: &'static str,
    /// The entry with the change: the changed value written into a copy of it.
    pub apply: fn(&mut AgentDef),
}

/// Where an adapter reads the settings it opens a session on, set when its process starts ([`AgentDef::model_at_open`]):
/// keys of a JSON object held in one environment variable, the rest of that object kept as it was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelAtOpen {
    /// The variable holding the object.
    pub env: &'static str,
    /// The object's key for each setting it takes (at most one per setting).
    pub keys: &'static [(AtOpen, &'static str)],
}

/// A session setting an adapter can take as it starts ([`ModelAtOpen::keys`]), by what it is, never by an agent's own
/// option id: the Gateway finds its value among the session's options by ACP's category for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AtOpen {
    /// The model (ACP category `model`).
    Model,
    /// The reasoning effort (ACP category `thought_level`).
    Effort,
}

impl ModelAtOpen {
    /// The object's key for `setting`, if it takes one.
    pub fn key(&self, setting: AtOpen) -> Option<&'static str> {
        self.keys.iter().find(|(s, _)| *s == setting).map(|(_, k)| *k)
    }

    /// The variable's value with each of `values` at its key (a setting it takes no key for is left out), over
    /// `current` (the value the process would get otherwise, if any). `Err` in words when `current` is not a JSON
    /// object: it is then left as it was and nothing is carried.
    pub fn value(&self, current: Option<&str>, values: &[(AtOpen, String)]) -> Result<String, String> {
        let mut obj = match current.map(str::trim).filter(|c| !c.is_empty()) {
            None => serde_json::Map::new(),
            Some(c) => match serde_json::from_str::<Value>(c) {
                Ok(Value::Object(o)) => o,
                Ok(_) => return Err(format!("{} is not a JSON object", self.env)),
                Err(e) => return Err(format!("{} does not read as JSON: {e}", self.env)),
            },
        };
        for (setting, v) in values {
            if let Some(k) = self.key(*setting) {
                obj.insert(k.to_owned(), Value::String(v.clone()));
            }
        }
        Ok(Value::Object(obj).to_string())
    }
}

/// An existing session's own settings, as its adapter's mode.
#[derive(Debug, Clone, PartialEq)]
pub enum Saved {
    /// It has none saved: it takes the owner's start mode from Settings.
    None,
    /// Its adapter's mode for them.
    Mode(String),
    /// Saved, but none of its adapter's modes is them (what they are, in words): no mode is sent.
    Unmatched(String),
}


/// The words for a slot an entry leaves empty through [`AgentDef::BASE`].
pub const NOT_YET: &str = "this agent doesn't offer this yet";

fn no_program(_: &Path) -> Vec<String> {
    Vec::new()
}

impl AgentDef {
    /// Every optional slot empty, with its reason in general words ([`NOT_YET`]), so an entry writes what it has and
    /// `..AgentDef::BASE` for the rest, and a new optional slot edits only this crate (audit, 7). Its other fields are
    /// placeholders every entry writes itself: no id, kind, label or look, no program, interface 0; the declaration
    /// test fails an entry that leaves any of those to it.
    pub const BASE: AgentDef = AgentDef {
        id: "",
        interface: 0,
        kind: AgentKind::of(""),
        label: "",
        launch: Launch { argv: no_program, per_folder: None, source: || "its source isn't said".into() },
        start_folders: StartFolders::NONE,
        modes: Vec::new,
        learns_options: false,
        reviews: false,
        quirks: Quirks { says: "none: a plain ACP client", shows_pages: false, pages: None, mcp_bounded_approval: false },
        steering: Offered::No(NOT_YET),
        steer_route: SteerRoute::Prompt,
        // ACP's own systemPrompt, where the agent advertises it; no sign-in told beyond `state`.
        instruction_route: InstructionRoute::Standard,
        signs_in: None,
        media: Media { images: false, files: false, blobs: false, image_limit: None, says: "text only" },
        sessions: None,
        history: None,
        subagents: None,
        fork: None,
        rewind: None,
        elsewhere: None,
        rules: RulesSource::Host(
            "kept by this app, per folder; revoke here",
            RulesHere { source: "host", none: "none given here", some: "{n} given here", every_folder: false, shared: false, shared_title: "" },
        ),
        memory: MemoryRoute::NotYet(NOT_YET),
        look: Look { name: "", short: "", icon: "", colour: "", hex: "", path: "" },
        why_not: &[(Slot::State, NOT_YET), (Slot::Sessions, NOT_YET), (Slot::History, NOT_YET), (Slot::Subagents, NOT_YET), (Slot::Elsewhere, NOT_YET)],
        own: None,
        saved_mode: None,
        saved_settings: None,
        model_at_open: None,
        folder: None,
        records: Records::None,
        memory_keys: MemoryKeys::BASE,
        fold: None,
        steer_attachments: false,
        checkout: None,
        permission_meta: None,
        copies: None,
        in_use: None,
        page_marker: None,
        pin: None,
        history_reader: None,
        changes: &[],
        footprint: RuntimeFootprint::EMPTY,
        pre_tool_hook: None,
        argv_static: None,
        source_static: None,
        acp_protocol: "auto",
        subagent_tool: None,
    };

    /// Resolve launch argv from Pure TOML `argv_static` when declared, else `launch.argv`.
    pub fn launch_argv(&self, program_dir: &Path) -> Vec<String> {
        if let Some(a) = self.argv_static {
            return a.iter().map(|s| (*s).to_owned()).collect();
        }
        (self.launch.argv)(program_dir)
    }

    /// Resolve source description from Pure TOML `source_static` when declared, else `launch.source`.
    pub fn launch_source(&self) -> String {
        if let Some(s) = self.source_static {
            return s.to_owned();
        }
        (self.launch.source)()
    }

    /// The development flag it is behind (its `agent.toml` table's `flag`), if any.
    pub fn flag(&self) -> Option<&'static str> {
        own::read(self.pin?).ok()?.1.flag.as_deref()
    }

    /// The flags of its changes ([`Change`]), as its `agent.toml` declares them (`changes`), in that order; none without a
    /// pin. Only these may switch a part of it, and only at the list's load.
    pub fn change_flags(&self) -> Vec<&'static str> {
        self.pin.and_then(|t| own::read(t).ok()).map(|(_, p)| p.changes.iter().map(String::as_str).collect()).unwrap_or_default()
    }

    /// Its pin, for an entry with an `own` slot (its adapter and the oldest version it supports); `Err` in words when
    /// it is missing, does not read, or is another entry's table: the entry is then not offered, and Settings › Agents
    /// says why (never a panic, audit 5).
    pub fn pin(&self) -> Result<&'static own::Pin, String> {
        let text = self.pin.ok_or_else(|| "not offered: its crate pins no adapter or minimum version (no agent.toml)".to_owned())?;
        match own::read(text) {
            Ok((id, p)) if id == self.id => Ok(p),
            Ok((id, _)) => Err(format!("not offered: its agent.toml is [{id}]'s, not [{}]'s", self.id)),
            Err(e) => Err(format!("not offered: {e}")),
        }
    }

    /// The words for an empty slot.
    pub fn why(&self, slot: Slot) -> &'static str {
        self.why_not.iter().find(|(s, _)| *s == slot).map(|(_, w)| *w).unwrap_or("not offered")
    }
}

/// One line per slot, as Settings shows it and the checks read it, before the agent has answered over ACP about its
/// sign-in (its sign-in is only ever what it answers, step 7).
pub fn contract(def: &AgentDef) -> Vec<SlotLine> {
    contract_signed(def, || None)
}

/// [`contract`], its "Signed in" line from `signed`: the agent's sign-in as it answered over ACP (step 7), never read
/// from its files.
pub fn contract_signed(def: &AgentDef, signed: impl FnOnce() -> Option<SignIn>) -> Vec<SlotLine> {
    let line = |slot: Slot, offered: bool, says: String| SlotLine { slot: slot.key().into(), name: slot.name().into(), offered, says, fault: None };
    let mut signed = Some(signed);
    Slot::ALL
        .iter()
        .map(|&slot| match slot {
            Slot::Start => line(slot, true, def.launch_source()),
            Slot::State => match signed.take().and_then(|f| f()) {
                Some(s) if s.signed_in => line(slot, true, s.what),
                Some(s) => line(slot, false, format!("not signed in: run `{}`", s.how)),
                // Not answered yet: its entry's own words for the slot (Antigravity's), else, where it declares how it
                // signs in, that it is known when a chat opens.
                None => match def.signs_in {
                    Some(si) if !(def.why_not.iter().any(|(s, _)| *s == slot) && def.why(slot) != AgentDef::BASE.why(slot)) => {
                        line(slot, true, format!("{}: known when a chat opens (its answer over ACP)", si.what))
                    }
                    _ => line(slot, true, def.why(slot).to_owned()),
                },
            },
            Slot::Quirks => line(slot, true, def.quirks.says.to_owned()),
            Slot::Steering => match def.steering {
                Offered::Yes(w) => line(slot, true, w.into()),
                Offered::No(w) => line(slot, false, w.into()),
            },
            Slot::Media => line(slot, true, def.media.says.into()),
            Slot::Sessions => match &def.sessions {
                Some(s) => line(slot, true, s.says.into()),
                None => line(slot, false, def.why(slot).into()),
            },
            Slot::History => match &def.history {
                Some(s) => line(slot, true, s.says.into()),
                None => line(slot, false, def.why(slot).into()),
            },
            Slot::Fork => match &def.fork {
                Some(f) => line(slot, true, f.says.into()),
                None => line(slot, false, match def.why(slot) {
                    "not offered" => CANT_FORK.into(),
                    w => w.into(),
                }),
            },
            Slot::Rewind => match (&def.rewind, &def.fork) {
                (Some(r), Some(_)) => line(slot, true, r.says.into()),
                _ => line(slot, false, match def.why(slot) {
                    "not offered" => CANT_REWIND.into(),
                    w => w.into(),
                }),
            },
            Slot::Subagents => match &def.subagents {
                Some(s) => line(slot, true, s.says.into()),
                None => line(slot, false, def.why(slot).into()),
            },
            Slot::Elsewhere => match &def.elsewhere {
                Some(s) => line(slot, true, s.says.into()),
                None => line(slot, false, def.why(slot).into()),
            },
            Slot::Rules => match &def.rules {
                RulesSource::Host(w, _) => line(slot, true, (*w).into()),
                RulesSource::Files { says, revoke, .. } => line(slot, revoke.is_some(), (*says).into()),
            },
            Slot::Memory => match def.memory {
                MemoryRoute::Host { says, .. } => line(slot, true, says.into()),
                MemoryRoute::NotYet(w) => line(slot, false, w.into()),
            },
            Slot::Look => line(slot, true, format!("{}, {}", def.look.name, def.look.colour.trim_start_matches("agent-"))),
        })
        .collect()
}

/// A plain name: it can't reach outside the folder it is looked for in.
pub fn plain(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `@agentclientprotocol/codex-acp@2.6.0` → "codex-acp 2.6.0".
pub fn source_of(package: &str) -> String {
    package.rsplit_once('@').map(|(name, v)| format!("{} {v}", name.rsplit('/').next().unwrap_or(name))).unwrap_or_default()
}

/// Every slot declared: one line per slot in the order of [`Slot::ALL`], each filled or not offered in words; written
/// for this interface; its own id, label, look and program (none left to [`AgentDef::BASE`]). The declaration test,
/// shared by the Gateway's test and the behaviour suite. `Err` names what is missing.
pub fn declares_every_slot(def: &AgentDef) -> Result<(), String> {
    let id = if def.id.is_empty() { "(an entry with no id)" } else { def.id };
    if def.interface != INTERFACE {
        return Err(format!("{id}: written for interface {}, this is {INTERFACE}", def.interface));
    }
    for (what, v) in [("id", def.id), ("kind", def.kind.key()), ("label", def.label), ("look's name", def.look.name), ("look's colour", def.look.colour)] {
        if v.trim().is_empty() {
            return Err(format!("{id}: no {what} of its own"));
        }
    }
    let lines = contract(def);
    let keys: Vec<&str> = lines.iter().map(|l| l.slot.as_str()).collect();
    if keys != Slot::ALL.iter().map(|s| s.key()).collect::<Vec<_>>() {
        return Err(format!("{id}: its slots are {keys:?}, not Slot::ALL"));
    }
    if let Some(l) = lines.iter().find(|l| l.says.trim().is_empty() || l.says == "not offered") {
        return Err(format!("{id}: {} has no words", l.slot));
    }
    if def.launch_argv(Path::new("/x")).is_empty() {
        return Err(format!("{id} has no program"));
    }
    changes_declared(def)
}

/// Its changes ([`Change`]) are exactly the ones its `agent.toml` declares: each change's flag declared there, each
/// declared flag one change's, none the flag the whole entry is behind. `Err` names the first that is not.
pub fn changes_declared(def: &AgentDef) -> Result<(), String> {
    let declared = def.change_flags();
    for (i, c) in def.changes.iter().enumerate() {
        if !declared.contains(&c.flag) {
            return Err(format!("{}: its change behind `{}` is not declared in its agent.toml's `changes`", def.id, c.flag));
        }
        if def.changes[..i].iter().any(|o| o.flag == c.flag) {
            return Err(format!("{}: two changes behind `{}`: one flag per change", def.id, c.flag));
        }
    }
    if let Some(f) = declared.iter().find(|f| !def.changes.iter().any(|c| c.flag == **f)) {
        return Err(format!("{}: its agent.toml declares `{f}`, which no change of it is behind", def.id));
    }
    if let Some(f) = def.flag().filter(|f| declared.contains(f)) {
        return Err(format!("{}: `{f}` is the flag the whole entry is behind, not a change's", def.id));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model carried at open: its key set, the rest of the object kept; none before gives an object of its own;
    /// a value that is not a JSON object is left alone, said in words.
    #[test]
    fn model_at_open_sets_its_key_and_keeps_the_rest() {
        let m = ModelAtOpen { env: "ADAPTER_CONFIG", keys: &[(AtOpen::Model, "model")] };
        let model = |v: &str| vec![(AtOpen::Model, v.to_owned())];
        assert_eq!(m.value(None, &model("m-2")).unwrap(), r#"{"model":"m-2"}"#);
        assert_eq!(m.value(Some("  "), &model("m-2")).unwrap(), r#"{"model":"m-2"}"#);
        let v: Value = serde_json::from_str(&m.value(Some(r#"{"model":"m-1","other":{"a":1}}"#), &model("m-2")).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({ "model": "m-2", "other": { "a": 1 } }));
        assert!(m.value(Some("[1]"), &model("m-2")).unwrap_err().contains("not a JSON object"));
        assert!(m.value(Some("{"), &model("m-2")).is_err());
        // A setting it has no key for is left out; one it has goes at its own key.
        assert_eq!(m.value(None, &[(AtOpen::Model, "m-2".into()), (AtOpen::Effort, "low".into())]).unwrap(), r#"{"model":"m-2"}"#);
        let both = ModelAtOpen { env: "ADAPTER_CONFIG", keys: &[(AtOpen::Model, "model"), (AtOpen::Effort, "effort_key")] };
        let v: Value = serde_json::from_str(&both.value(Some(r#"{"x":1}"#), &[(AtOpen::Model, "m-2".into()), (AtOpen::Effort, "low".into())]).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({ "x": 1, "model": "m-2", "effort_key": "low" }));
        assert_eq!(both.key(AtOpen::Effort), Some("effort_key"));
        assert_eq!(AgentDef::BASE.model_at_open, None);
    }

    /// BASE leaves every optional slot empty and says why in general words; only the fields every entry writes itself
    /// (id, label, look, program, interface) fail the declaration test.
    #[test]
    fn base_says_why_each_optional_slot_is_empty() {
        let b = &AgentDef::BASE;
        assert!(b.sessions.is_none() && b.history.is_none() && b.subagents.is_none() && b.fork.is_none() && b.rewind.is_none() && b.elsewhere.is_none());
        for l in contract(b) {
            assert!(!l.says.trim().is_empty() && l.says != "not offered", "{}: no words", l.slot);
        }
        for slot in ["sessions", "history", "subagents", "elsewhere"] {
            assert_eq!(contract(b).into_iter().find(|l| l.slot == slot).unwrap().says, NOT_YET);
        }
        assert!(declares_every_slot(b).unwrap_err().contains("interface 0"));
        // No route or label declared: not captured (`agents-declare-route-and-label`).
        assert_eq!(b.memory_keys.capture, None);
        let no_kind = AgentDef { id: "x", interface: INTERFACE, label: "x", look: Look { name: "X", short: "x", icon: "", colour: "agent-x", hex: "#000", path: "" }, ..AgentDef::BASE };
        assert_eq!(declares_every_slot(&no_kind), Err("x: no kind of its own".into()));
        let written = AgentDef { kind: AgentKind::of("x"), ..no_kind };
        assert_eq!(declares_every_slot(&written), Err("x has no program".into()));
        let started = AgentDef { launch: Launch { argv: |_| vec!["x".into()], ..AgentDef::BASE.launch }, ..written };
        assert_eq!(declares_every_slot(&started), Ok(()));
    }

    /// The route: an entry's changes are exactly the ones its agent.toml declares (`changes`), one flag per change,
    /// never the flag the whole entry is behind; BASE has none.
    #[test]
    fn changes_are_exactly_the_declared_ones() {
        assert!(AgentDef::BASE.changes.is_empty() && AgentDef::BASE.change_flags().is_empty());
        const SEEN: &[Change] = &[Change { flag: "seen-change", apply: |d| d.reviews = true }];
        let pin: &'static str = "[x]\nminimum = \"1\"\nflag = \"agent-x\"\nchanges = [\"seen-change\"]\n";
        let ok = AgentDef { id: "x", pin: Some(pin), changes: SEEN, ..AgentDef::BASE };
        assert_eq!(ok.change_flags(), ["seen-change"]);
        assert_eq!(changes_declared(&ok), Ok(()));
        let undeclared = AgentDef { pin: Some("[x]\nminimum = \"1\"\n"), ..ok };
        assert!(changes_declared(&undeclared).unwrap_err().contains("not declared"));
        let stale = AgentDef { changes: &[], ..ok };
        assert!(changes_declared(&stale).unwrap_err().contains("no change of it is behind"));
        const TWICE: &[Change] = &[Change { flag: "seen-change", apply: |d| d.reviews = true }, Change { flag: "seen-change", apply: |_| {} }];
        assert!(changes_declared(&AgentDef { changes: TWICE, ..ok }).unwrap_err().contains("one flag per change"));
        let whole = AgentDef { pin: Some("[x]\nminimum = \"1\"\nflag = \"seen-change\"\nchanges = [\"seen-change\"]\n"), ..ok };
        assert!(changes_declared(&whole).unwrap_err().contains("whole entry"));
        let mut changed = ok;
        (ok.changes[0].apply)(&mut changed);
        assert!(changed.reviews && !ok.reviews);
    }

    /// B14: BASE shows no pages, so it has no page marker and no folder of pages, and passes the suite's pages case; a
    /// marker or a folder from an agent that shows no pages, or a marker that can't open a reference, fails it.
    #[cfg(feature = "suite")]
    #[test]
    fn base_shows_no_pages_and_the_pages_case_holds_it() {
        let b = &AgentDef::BASE;
        assert!(!b.quirks.shows_pages && b.quirks.pages.is_none() && b.page_marker.is_none());
        behaviour::pages(b);
        let fails = |d: AgentDef| std::panic::catch_unwind(move || behaviour::pages(&d)).is_err();
        assert!(fails(AgentDef { page_marker: Some("::x{"), ..AgentDef::BASE }));
        assert!(fails(AgentDef { quirks: Quirks { says: "", shows_pages: false, pages: Some(".x/pages"), mcp_bounded_approval: false }, ..AgentDef::BASE }));
        let shows = |m, p| AgentDef { quirks: Quirks { says: "", shows_pages: true, pages: p, mcp_bounded_approval: false }, page_marker: m, ..AgentDef::BASE };
        behaviour::pages(&shows(Some("::x-vis{"), Some(".x/pages")));
        for (m, p) in [(Some(""), None), (Some("::x"), None), (Some("a\nb{"), None), (None, Some("/abs")), (None, Some("../up"))] {
            assert!(fails(shows(m, p)), "{m:?} {p:?} passed");
        }
    }

    /// B15: BASE names no folder and gets none; an entry that names a folder gets only that one, found where the Gateway
    /// keeps it; the suite's case fails an entry whose start uses a folder it doesn't name, or names one its start doesn't use.
    #[cfg(feature = "suite")]
    #[test]
    fn an_entry_gets_only_the_folders_it_names() {
        let at = FoldersAt { app: "/app".into(), state: "/state".into(), review: "/state/review".into() };
        assert_eq!(AgentDef::BASE.start_folders.find(&at), GivenFolders::default());
        behaviour::start_folders(&AgentDef::BASE);
        let sessions_only = StartFolders { sessions: Some("own-sessions"), ..StartFolders::NONE };
        assert_eq!(sessions_only.find(&at), GivenFolders { sessions: Some("/state/own-sessions".into()), ..GivenFolders::default() });
        let program = StartFolders { program: Some("own-program"), ..StartFolders::NONE };
        assert_eq!(program.find(&at), GivenFolders { program: Some("/app/own-program".into()), ..GivenFolders::default() });
        let review = StartFolders { review: true, ..StartFolders::NONE };
        assert_eq!(review.find(&at), GivenFolders { review: Some("/state/review".into()), ..GivenFolders::default() });
        fn uses_program(p: &Path) -> Vec<String> {
            vec!["x".into(), p.display().to_string()]
        }
        fn per_folder(c: &LaunchCtx) -> Vec<String> {
            vec!["--session-dir".into(), c.session_dir.display().to_string()]
        }
        let launch = |argv: fn(&Path) -> Vec<String>, per_folder| Launch { argv, per_folder, ..AgentDef::BASE.launch };
        let entry = |launch, start_folders| AgentDef { id: "x", launch, start_folders, ..AgentDef::BASE };
        behaviour::start_folders(&entry(launch(uses_program, None), program));
        behaviour::start_folders(&entry(launch(|_| vec!["x".into()], Some(per_folder)), sessions_only));
        let fails = |d: AgentDef| std::panic::catch_unwind(move || behaviour::start_folders(&d)).is_err();
        assert!(fails(entry(launch(uses_program, None), StartFolders::NONE)), "uses its program's folder unnamed");
        assert!(fails(entry(launch(|_| vec!["x".into()], Some(per_folder)), StartFolders::NONE)), "uses a sessions folder unnamed");
        assert!(fails(entry(launch(|_| vec!["x".into()], None), program)), "names a program folder it doesn't use");
        assert!(fails(entry(launch(|_| vec!["x".into()], None), review)), "names the review folder it doesn't use");
    }

    /// A pin missing, unreadable or another entry's is never a panic: the entry is not offered and says why (step 3).
    #[test]
    fn a_pin_that_does_not_read_says_why() {
        let with = |pin| AgentDef { id: "x", pin, ..AgentDef::BASE };
        assert!(with(None).pin().unwrap_err().contains("no agent.toml"));
        assert!(with(Some("[x\nminimum = ")).pin().unwrap_err().contains("does not read"));
        assert!(with(Some("[y]\nminimum = \"1.0.0\"\n")).pin().unwrap_err().contains("[y]'s, not [x]'s"));
        assert!(with(Some("[x]\nminimum = \"1.0.0\"\n[z]\nminimum = \"1.0.0\"\n")).pin().unwrap_err().contains("exactly one table"));
        let ok = with(Some("[x]\nadapter = \"@a/b@1.2.3\"\nminimum = \"1.0.0\"\nflag = \"f\"\ndownload = \"https://x\"\n"));
        assert_eq!(ok.pin().unwrap().minimum, "1.0.0");
        assert_eq!(ok.flag(), Some("f"));
        assert_eq!(own::adapter_in(ok.pin.unwrap()), "@a/b@1.2.3");
    }
}
