//! Agent's own folder or Pioneer's (behind the `agent-folders` development flag: "a
//! feature that allows you to call out to use the default directory or to use an alternate. 1.) removes cross
//! contamination from canonical install and pioneer if desired. 2.) testing isolation"). Design and the
//! runs: "Agent folders: what moving one means".
//!
//! Each agent keeps its settings, chats and usually its sign-in in one folder of its own install (`~/.claude`,
//! `~/.codex`, `~/.gemini`). Per agent, Settings › Agents chooses that folder (the default) or Pioneer's own for it,
//! `<the instance's data folder>/agents/<agent id>/` (the data folder is the one holding the state folder: for
//! test, `~/.local/share/pioneer-chat/test/agents/<id>/`). An instance can hold every agent to Pioneer's folders
//! (`PIONEER_CHAT_AGENT_FOLDERS=pioneer`, test's own), whatever the setting says.
//!
//! How an agent is moved is data in its entry ([`Move`]: the variables and the arguments it is started with, `{dir}`
//! standing for Pioneer's folder for it), one mechanism for every agent: nothing here asks which agent it is. The
//! readers of what an agent keeps now (Recent, "always" answers, its sign-in) read [`super::Home::env`], which takes
//! the moved variables of the agents on Pioneer's folders ([`publish`]). An existing chat is read from the folder it
//! ran in: the Gateway records it per chat ([`wire:RanIn`]) and every reader of a chat's own records (its
//! file, history, sub-agents, saved settings, the session viewer) goes through one seam, [`home_for`].
//!
//! With the flag off nothing here is used: no agent is moved, the setting and the instance setting are ignored, and
//! [`super::Home::env`] reads the process's own variables only, as before.

use std::path::{Path, PathBuf};

use wire::{AgentFolder, AppSettings, RanIn};

use super::AgentDef;

// How an agent is moved (its entry's data) and which folders are in use now live in `agent-slots` (the crate split).
pub use agent_slots::folder::{Move, found_in, in_use_var, publish};

/// The instance setting that holds every agent to Pioneer's folders: `pioneer` (anything else: the setting decides).
pub const FORCE_VAR: &str = "PIONEER_CHAT_AGENT_FOLDERS";

/// The agents' folders for one Gateway: whether the instance holds every agent to
/// Pioneer's, and where Pioneer's folders are.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Folders {
    /// The instance holds every agent to Pioneer's folders.
    pub forced: bool,
    /// `<the instance's data folder>/agents`.
    pub root: PathBuf,
}

impl Folders {
    /// From the state folder (`<data>/state`, or a release's `<data>/gateway`: Pioneer's folders are
    /// `<data>/agents`) and the instance setting's value.
    pub fn new(state_dir: &Path, force: Option<&str>) -> Self {
        let data = state_dir.parent().unwrap_or(state_dir);
        Self { forced: force.map(str::trim) == Some("pioneer"), root: data.join("agents") }
    }

    /// From the state folder and the process's `PIONEER_CHAT_AGENT_FOLDERS`.
    pub fn from_env(state_dir: &Path) -> Self {
        Self::new(state_dir, std::env::var(FORCE_VAR).ok().as_deref())
    }

    /// Pioneer's own folder for the agent `id`.
    pub fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id.replace('/', "_"))
    }

    /// Pioneer's folder for the agent, when it runs on it: its entry movable, and the instance forcing
    /// it or the agent's setting `pioneer`. `None`: its own install's folder.
    pub fn in_use(&self, def: &AgentDef, app: &AppSettings) -> Option<PathBuf> {
        if def.folder.is_none() {
            return None;
        }
        let chosen = app.agents.get(def.id).and_then(|a| a.folder.as_deref()) == Some("pioneer");
        (self.forced || chosen).then(|| self.dir(def.id))
    }

    /// Every agent's moved variables, for the agents on Pioneer's folders (what [`publish`] takes).
    pub fn vars(&self, defs: &[&'static AgentDef], app: &AppSettings) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        for d in defs {
            if let (Some(dir), Some(m)) = (self.in_use(d, app), d.folder.as_ref()) {
                out.extend(env_of(m, &dir).into_iter().map(|(k, v)| (k, PathBuf::from(v))));
            }
        }
        out
    }

    /// Each moved agent's Pioneer folder, by agent id (what [`publish`] takes with the variables).
    pub fn dirs(&self, defs: &[&'static AgentDef], app: &AppSettings) -> Vec<(String, PathBuf)> {
        defs.iter().filter_map(|d| Some((d.id.to_owned(), self.in_use(d, app)?))).collect()
    }

    /// The record a chat whose agent session starts now gets: the folder its agent runs on now.
    pub fn ran_in_now(&self, def: &AgentDef, app: &AppSettings) -> Option<RanIn> {
        Some(match self.in_use(def, app) {
            Some(dir) => RanIn::Pioneer(dir.display().to_string()),
            None => RanIn::Own,
        })
    }

    /// Where an existing chat's agent starts (the owner's rules: a chat continues in the folder it ran in):
    /// `Ok(Some(dir))` Pioneer's folder it ran in, `Ok(None)` its own install's (no record: a chat from before agent
    /// folders). `Err(words)`: an instance that holds every agent to Pioneer's never starts one in the person's own
    /// folder, so a chat that ran there opens read-only, saying so. For an agent with no folder to move: the folder in use now.
    pub fn continues_in(&self, def: &AgentDef, ran_in: Option<&RanIn>, app: &AppSettings) -> Result<Option<PathBuf>, String> {
        if def.folder.is_none() {
            return Ok(self.in_use(def, app));
        }
        match ran_in {
            Some(RanIn::Pioneer(dir)) => Ok(Some(PathBuf::from(dir))),
            _ => self.held(def, ran_in).map_or(Ok(None), Err),
        }
    }

    /// Why a chat opens read-only here (see [`Self::continues_in`]): it ran in the person's own folder and this
    /// instance holds every agent to Pioneer's. `None` otherwise.
    pub fn held(&self, def: &AgentDef, ran_in: Option<&RanIn>) -> Option<String> {
        if !self.forced || def.folder.is_none() || matches!(ran_in, Some(RanIn::Pioneer(_))) {
            return None;
        }
        let me = crate::about::instance().unwrap_or_else(|| "this instance".to_owned());
        Some(format!("this chat ran in your own {} folder; {me} keeps to its own folders", def.look.name))
    }

    /// What Settings › Agents shows of the agent's folder: `None` for an entry that can't move.
    pub fn shown(&self, g: &crate::agent::SlotGuard, def: &AgentDef, app: &AppSettings) -> Option<AgentFolder> {
        let m = def.folder.as_ref()?;
        let dir = self.dir(def.id);
        // Its sign-in as it answered over ACP (step 7).
        let state = crate::agent::state_of(g, def);
        Some(AgentFolder {
            pioneer: self.in_use(def, app).is_some(),
            forced: self.forced,
            dir: dir.display().to_string(),
            signed_in: state.as_ref().map(|s| s.signed_in),
            login: state.map(|s| login(m, &dir, &s.how)),
            // Recent from what it lists over ACP.
            acp_lists: g.lists_over_acp(def),
        })
    }
}

/// A variable of the process, empty counted as unset.
fn var(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn fill(v: &str, dir: &Path) -> String {
    v.replace("{dir}", &dir.display().to_string())
}

/// The variables the move sets, for Pioneer's folder `dir`.
pub fn env_of(m: &Move, dir: &Path) -> Vec<(String, String)> {
    m.env.iter().map(|(k, v)| ((*k).to_owned(), fill(v, dir))).collect()
}

/// The arguments the move adds, for Pioneer's folder `dir`.
pub fn args_of(m: &Move, dir: &Path) -> Vec<String> {
    m.args.iter().map(|a| fill(a, dir)).collect()
}

/// The agent's own sign-in command, run in Pioneer's folder: its variables first (`CODEX_HOME=… codex login`). An agent
/// moved by arguments only signs in as its own does.
pub fn login(m: &Move, dir: &Path, how: &str) -> String {
    let vars: Vec<String> = env_of(m, dir).into_iter().map(|(k, v)| format!("{k}={v}")).collect();
    if vars.is_empty() { how.to_owned() } else { format!("{} {how}", vars.join(" ")) }
}

/// The program, arguments and variables of a start on Pioneer's folder `dir`: the move's variables replace any of the
/// same name; its arguments follow the entry's own. The folders it needs are made (never anything inside them).
pub fn apply(m: &Move, dir: &Path, argv: &mut Vec<String>, env: &mut Vec<(String, String)>) {
    let _ = std::fs::create_dir_all(dir);
    for f in m.make {
        let _ = std::fs::create_dir_all(fill(f, dir));
    }
    for (k, v) in env_of(m, dir) {
        env.retain(|(x, _)| *x != k);
        env.push((k, v));
    }
    argv.extend(args_of(m, dir));
}

/// The one seam every reader of an existing chat's own records goes through: the [`super::Home`] of the folder
/// the chat ran in, never just the folder in use now. Its record says Pioneer's folder: that folder, by its entry's
/// move; its own install's, or no record (a chat from before agent folders): the agent's own install's folder (the
/// process's own variables).
pub fn home_for(_folders: &Folders, def: Option<&AgentDef>, ran_in: Option<&RanIn>) -> super::Home {
    let moved = match (def.and_then(|d| d.folder.as_ref()), ran_in) {
        (Some(m), Some(RanIn::Pioneer(dir))) => env_of(m, Path::new(dir)),
        _ => Vec::new(),
    };
    super::Home::with_vars(&super::AGENTS, |k| moved.iter().find(|(v, _)| v == k).map(|(_, p)| PathBuf::from(p)).or_else(|| var(k)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AGENTS, by_id};

    fn app(pairs: &[(&str, &str)]) -> AppSettings {
        let mut a = AppSettings::default();
        for (id, f) in pairs {
            a.agents.entry((*id).to_owned()).or_default().folder = Some((*f).to_owned());
        }
        a
    }

    /// Pioneer's folders sit beside the state folder, in `agents/<id>` (test's: `…/test/agents/claude`).
    #[test]
    fn pioneers_folder_is_beside_the_state() {
        let f = Folders::new(Path::new("/d/test/state"), None);
        assert_eq!(f.dir("claude"), PathBuf::from("/d/test/agents/claude"));
        assert_eq!(f.dir("harness/builder"), PathBuf::from("/d/test/agents/harness_builder"));
        let release = Folders::new(Path::new("/h/.pioneer/data/gateway"), None);
        assert_eq!(release.dir("codex"), PathBuf::from("/h/.pioneer/data/agents/codex"));
    }

    /// The default is the agent's own folder; `pioneer` moves that agent only; the instance setting moves
    /// every movable agent whatever the setting says; our harness's agents have no folder of an install to move.
    #[test]
    fn the_setting_moves_one_and_the_instance_moves_all() {
        let f = Folders::new(Path::new("/d/s/state"), None);
        let claude = by_id("claude").unwrap();
        let codex = by_id("codex").unwrap();
        assert_eq!(f.in_use(claude, &AppSettings::default()), None, "the default: its own folder");
        let a = app(&[("claude", "pioneer"), ("codex", "own")]);
        assert_eq!(f.in_use(claude, &a), Some(PathBuf::from("/d/s/agents/claude")));
        assert_eq!(f.in_use(codex, &a), None);
        assert_eq!(f.vars(&AGENTS, &a), vec![("CLAUDE_CONFIG_DIR".to_owned(), PathBuf::from("/d/s/agents/claude"))]);
        let forced = Folders::new(Path::new("/d/s/state"), Some("pioneer"));
        for id in ["claude", "codex", "antigravity"] {
            assert_eq!(forced.in_use(by_id(id).unwrap(), &a), Some(PathBuf::from(format!("/d/s/agents/{id}"))), "{id}: forced");
        }
        for id in ["harness/builder", "harness/agent1"] {
            assert_eq!(forced.in_use(by_id(id).unwrap(), &a), None, "{id}: already Pioneer's own");
            assert_eq!(forced.shown(&crate::agent::SlotGuard::default(), by_id(id).unwrap(), &a), None);
        }
        let other = Folders::new(Path::new("/d/s/state"), Some("own"));
        assert!(!other.forced, "only `pioneer` forces");
    }

    /// Each agent's move, as its entry declares it (the runs): Claude Code by CLAUDE_CONFIG_DIR, Codex by
    /// CODEX_HOME (made first), Antigravity by `--gemini-dir <dir>/gemini --app-data-dir app` (a relative name: an
    /// absolute one is refused), and OpenCode's shape, the four XDG folders.
    #[test]
    fn each_entry_moves_by_its_own_data() {
        let dir = std::env::temp_dir().join(format!("agent-folder-{}", std::process::id()));
        let start = |id: &str| {
            let d = by_id(id).unwrap();
            let mut argv = d.launch_argv(Path::new("/H"));
            let mut env = vec![("CODEX_HOME".to_owned(), "/before".to_owned()), ("CODEX_PATH".to_owned(), "/bin/codex".to_owned())];
            apply(d.folder.as_ref().unwrap(), &dir.join(id), &mut argv, &mut env);
            (argv, env)
        };
        let (argv, env) = start("claude");
        assert!(env.contains(&("CLAUDE_CONFIG_DIR".into(), dir.join("claude").display().to_string())) && argv.iter().all(|a| !a.contains("agent-folder")));
        let (_, env) = start("codex");
        assert!(env.contains(&("CODEX_HOME".into(), dir.join("codex").display().to_string())) && !env.iter().any(|(_, v)| v == "/before"), "{env:?}");
        assert!(env.contains(&("CODEX_PATH".into(), "/bin/codex".into())), "the rest of its start is kept");
        assert!(dir.join("codex").is_dir(), "Codex's folder is made before it starts");
        let (argv, env) = start("antigravity");
        let g = dir.join("antigravity/gemini").display().to_string();
        assert_eq!(argv[argv.len() - 4..], ["--gemini-dir".to_owned(), g.clone(), "--app-data-dir".into(), "app".into()]);
        assert!(!env.iter().any(|(k, _)| k.starts_with("GEMINI")) && Path::new(&g).is_dir());
        let opencode = Move {
            env: &[("XDG_DATA_HOME", "{dir}/data"), ("XDG_CONFIG_HOME", "{dir}/config"), ("XDG_STATE_HOME", "{dir}/state"), ("XDG_CACHE_HOME", "{dir}/cache")],
            args: &[],
            make: &[],
        };
        assert_eq!(env_of(&opencode, Path::new("/t/opencode"))[0], ("XDG_DATA_HOME".into(), "/t/opencode/data".into()));
        assert_eq!(login(&opencode, Path::new("/t/o"), "opencode auth login"), "XDG_DATA_HOME=/t/o/data XDG_CONFIG_HOME=/t/o/config XDG_STATE_HOME=/t/o/state XDG_CACHE_HOME=/t/o/cache opencode auth login");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings shows whether it is signed in as it answered over ACP (step 7), with the command for Pioneer's folder;
    /// until it answers (Antigravity, never asked here), none is said.
    #[test]
    fn signed_in_is_read_in_pioneers_folder() {
        let state = std::env::temp_dir().join(format!("agent-folder-shown-{}", std::process::id())).join("state");
        let f = Folders::new(&state, None);
        let g = crate::agent::SlotGuard::default();
        let claude = by_id("claude").unwrap();
        let s = f.shown(&g, claude, &AppSettings::default()).unwrap();
        assert!(!s.pioneer && !s.forced && s.signed_in.is_none() && s.login.is_none(), "{s:?}");
        g.heard(claude, false, vec![]);
        let s = f.shown(&g, claude, &AppSettings::default()).unwrap();
        assert_eq!(s.signed_in, Some(false), "{s:?}");
        assert_eq!(s.login.as_deref(), Some(format!("CLAUDE_CONFIG_DIR={} claude, then /login", f.dir("claude").display()).as_str()));
        g.heard(claude, true, vec![]);
        assert_eq!(f.shown(&g, claude, &app(&[("claude", "pioneer")])).map(|s| (s.pioneer, s.signed_in)), Some((true, Some(true))));
        let codex_def = by_id("codex").unwrap();
        g.heard(codex_def, false, vec![]);
        let codex = f.shown(&g, codex_def, &AppSettings::default()).unwrap();
        assert_eq!((codex.signed_in, codex.login.unwrap()), (Some(false), format!("CODEX_HOME={} codex login", f.dir("codex").display())));
        let ag = f.shown(&g, by_id("antigravity").unwrap(), &AppSettings::default()).unwrap();
        assert_eq!((ag.signed_in, ag.login), (None, None));
        let _ = std::fs::remove_dir_all(state.parent().unwrap());
    }

    /// The one seam: a chat is read from the folder it ran in, never just the folder in use now.
    /// Pioneer's folder by its entry's move; its own install's, or no record (from before agent folders),
    /// the process's own variables, whatever folder is in use now.
    #[test]
    fn a_chat_is_read_from_the_folder_it_ran_in() {
        let claude = by_id("claude").unwrap();
        let p = RanIn::Pioneer("/d/test/agents/claude".into());
        let own = super::super::Home::with_vars(&super::super::AGENTS, var);
        let forced = Folders::new(Path::new("/d/test/state"), Some("pioneer"));
        assert_eq!(home_for(&forced, Some(claude), None), own, "no record: its own install's");
        assert_eq!(home_for(&forced, Some(claude), Some(&RanIn::Own)), own);
        let moved = home_for(&forced, Some(claude), Some(&p));
        let d = |h: &super::super::Home, v: &str| h.dir(v).map(Path::to_path_buf);
        assert_eq!((d(&moved, "CLAUDE_CONFIG_DIR"), d(&moved, "CODEX_HOME"), moved.home.clone()), (Some(PathBuf::from("/d/test/agents/claude")), d(&own, "CODEX_HOME"), own.home.clone()));
        let codex = home_for(&forced, by_id("codex"), Some(&RanIn::Pioneer("/d/test/agents/codex".into())));
        assert_eq!((d(&codex, "CODEX_HOME"), d(&codex, "CLAUDE_CONFIG_DIR")), (Some(PathBuf::from("/d/test/agents/codex")), d(&own, "CLAUDE_CONFIG_DIR")));
        // Our harness's agents have no install folder to move: their Home is the process's.
        assert_eq!(home_for(&forced, by_id("harness/builder"), Some(&RanIn::Pioneer("/x".into()))), own);
    }

    /// A chat starting now records the folder its agent runs on.
    #[test]
    fn a_starting_chat_records_the_folder_in_use() {
        let claude = by_id("claude").unwrap();
        let on = Folders::new(Path::new("/d/s/state"), None);
        assert_eq!(on.ran_in_now(claude, &AppSettings::default()), Some(RanIn::Own));
        assert_eq!(on.ran_in_now(claude, &app(&[("claude", "pioneer")])), Some(RanIn::Pioneer("/d/s/agents/claude".into())));
        let forced = Folders::new(Path::new("/d/s/state"), Some("pioneer"));
        assert_eq!(forced.dirs(&AGENTS, &AppSettings::default()).iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["codex", "claude", "antigravity", "opencode"]);
        // The record as the Gateway keeps it: `{"on":"pioneer","dir":…}`, `{"on":"own"}`; none is left out.
        assert_eq!(serde_json::to_string(&RanIn::Pioneer("/a".into())).unwrap(), r#"{"on":"pioneer","dir":"/a"}"#);
        assert_eq!(serde_json::to_string(&RanIn::Own).unwrap(), r#"{"on":"own"}"#);
    }

    /// A chat continues in the folder it ran in; an instance holding every agent to Pioneer's opens one that ran in the
    /// person's own folder read-only (never starting it there).
    #[test]
    fn a_chat_continues_in_the_folder_it_ran_in() {
        let claude = by_id("claude").unwrap();
        let p = RanIn::Pioneer("/d/s/agents/claude".into());
        let a = app(&[("claude", "pioneer")]);
        let on = Folders::new(Path::new("/d/s/state"), None);
        assert_eq!(on.continues_in(claude, Some(&RanIn::Own), &a), Ok(None), "its own, though Pioneer's is chosen now");
        assert_eq!(on.continues_in(claude, None, &a), Ok(None), "no record: its own install's");
        assert_eq!(on.continues_in(claude, Some(&p), &AppSettings::default()), Ok(Some(PathBuf::from("/d/s/agents/claude"))));
        let forced = Folders::new(Path::new("/d/s/state"), Some("pioneer"));
        assert_eq!(forced.continues_in(claude, Some(&p), &a), Ok(Some(PathBuf::from("/d/s/agents/claude"))));
        for r in [None, Some(&RanIn::Own)] {
            let w = forced.continues_in(claude, r, &a).unwrap_err();
            assert!(w.starts_with("this chat ran in your own Claude folder; ") && w.ends_with(" keeps to its own folders"), "{w}");
        }
        assert_eq!(forced.held(by_id("harness/builder").unwrap(), None), None, "nothing of an install to keep away from");
    }

    /// The readers read the folder in use: a moved variable is read before the process's own.
    #[test]
    fn home_reads_the_moved_folder() {
        let h = super::super::Home::with_vars(&super::super::AGENTS, |k| (k == "CODEX_HOME").then(|| PathBuf::from("/p/agents/codex")));
        assert_eq!(h.dir("CODEX_HOME"), Some(Path::new("/p/agents/codex")));
        assert_eq!(h.dir("CLAUDE_CONFIG_DIR"), Some(h.home.join(".claude").as_path()));
    }
}
