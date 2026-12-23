//! The agents as the page shows them: each one's name, icon, colour, media, how its
//! approvals and past conversations read, all from its entry in the registry the page already
//! receives. Declared as a context by the page root (`AgentsCtx`); the parts read it, never asking
//! which agent it is. Zed's own agent is not an agent here (it is never started), only a source of
//! read-only conversations, so it has its fallback look.

use std::{cell::RefCell, collections::HashMap};

use dioxus::prelude::*;
use wire::{AgentEntry, AgentKind, AgentLook, MediaCaps, Registry};

/// The registry, declared for every part of the page.
#[derive(Clone, Copy)]
pub struct AgentsCtx(pub ReadSignal<Registry>);

impl AgentsCtx {
    /// The entry of a kind of agent (the first, for our harness's two).
    pub fn of_kind(&self, kind: AgentKind) -> Option<AgentEntry> {
        self.0.read().agents.iter().find(|a| a.kind == kind).cloned()
    }

    pub fn of_id(&self, id: &str) -> Option<AgentEntry> {
        self.0.read().agents.iter().find(|a| a.id.0 == id).cloned()
    }

    /// Whether the development flag `name` is on for this host (rule 8; `wire::devflags`): a part of the page
    /// behind a flag shows only when it is. Before the registry arrives, every flag is off.
    pub fn on(&self, name: &str) -> bool {
        self.0.read().dev_flags.on(name)
    }

    /// One entry per kind, in the registry's order (whose records and approvals they are).
    pub fn families(&self) -> Vec<AgentEntry> {
        let mut seen = std::collections::HashSet::new();
        self.0.read().agents.iter().filter(|a| seen.insert(a.kind)).cloned().collect()
    }
}

thread_local! {
    /// The registry the page declared ([`declare`]), for a caller outside the component tree under it: the chat
    /// model's handlers (a turn's end reading whether its agent shows pages, a permission request's extension keys)
    /// run from tasks whose scope is above the page's. Until such a call found no registry and fell back, by
    /// chance, on the page's own branches (`legacy_look.rs`, the right answers for today's agents); with those gone it
    /// must find the registry.
    static DECLARED: std::cell::Cell<Option<AgentsCtx>> = const { std::cell::Cell::new(None) };
}

/// Declares `c` for the whole page: as a context (the components under it) and for the calls from outside them.
pub fn declare(c: AgentsCtx) -> AgentsCtx {
    DECLARED.with(|d| d.set(Some(c)));
    c
}

/// The declared registry, when called inside the page: the context where a component under it asks, else the one
/// the page declared (outside the page, as in a unit test: none).
fn ctx() -> Option<AgentsCtx> {
    scoped().or_else(|| DECLARED.with(|d| d.get()))
}

/// The registry as a component under the page sees it; `None` outside one. The flags ([`on`]) are asked only this
/// way, as before: a flag asked from outside the page's components reads off.
fn scoped() -> Option<AgentsCtx> {
    dioxus::dioxus_core::Runtime::try_current()?.try_current_scope_id()?;
    try_consume_context::<AgentsCtx>()
}

/// Every agent in the registry, in its order (outside the page, or before it arrives: none).
pub fn all() -> Vec<AgentEntry> {
    ctx().map(|c| c.0.read().agents.clone()).unwrap_or_default()
}

/// Whether the development flag `name` is on (`AgentsCtx::on`), from any part of the page; outside one (a unit
/// test), off.
pub fn on(name: &str) -> bool {
    scoped().is_some_and(|c| c.on(name))
}

/// [`on`], without the caller (an effect) running again when the registry changes.
pub fn on_untracked(name: &str) -> bool {
    scoped().is_some_and(|c| c.0.peek().dev_flags.on(name))
}

/// Before the registry arrives, and for what no entry or source declares: a plain look.
fn fallback(kind: AgentKind) -> AgentLook {
    let k = kind.key();
    AgentLook { name: k.into(), short: k.into(), icon: k.into(), colour: "blue".into(), hex: "#a9b1d6".into(), path: String::new() }
}

/// How a kind of agent is shown: its entry's look, else (a source of read-only conversations, as Zed's threads) the
/// look its source declares, else the plain fallback.
pub fn look(kind: AgentKind) -> AgentLook {
    ctx()
        .and_then(|c| c.of_kind(kind).and_then(|a| a.look).or_else(|| c.0.read().sources.iter().find(|s| s.kind == kind).map(|s| s.look.clone())))
        .unwrap_or_else(|| fallback(kind))
}

/// How one agent is shown (by its id: our harness's two have their own names).
pub fn look_of_id(id: &str, kind: AgentKind) -> AgentLook {
    ctx().and_then(|c| c.of_id(id)).and_then(|a| a.look).unwrap_or_else(|| look(kind))
}

/// What the message box may send a kind of agent.
pub fn media(kind: AgentKind) -> Option<MediaCaps> {
    ctx().and_then(|c| c.of_kind(kind)).and_then(|a| a.media)
}

/// Whether a chat of this agent has Review changes (its entry keeps snapshots the host reads; our harness).
/// Before the registry arrives: no.
pub fn reviews(id: &str) -> bool {
    ctx().and_then(|c| c.of_id(id)).is_some_and(|a| a.reviews)
}

/// Whether an agent forks a chat, and its words (its entry's "Fork a chat" line); `None`
/// before the registry arrives.
pub fn fork_line(id: &str) -> Option<(bool, String)> {
    let a = ctx()?.of_id(id)?;
    let l = a.contract.iter().find(|l| l.slot == "fork")?;
    Some((l.offered, l.says.clone()))
}

/// Whether an agent rewinds a chat, and its words (its entry's "Rewind a chat" line); `None`
/// before the registry arrives, and for what isn't an agent (a sub-agent's own view).
pub fn rewind_line(id: &str) -> Option<(bool, String)> {
    let a = ctx()?.of_id(id)?;
    let l = a.contract.iter().find(|l| l.slot == "rewind")?;
    Some((l.offered, l.says.clone()))
}

/// The read-only source that is not an agent (Zed's threads) whose rows Recent lists under `source`, as its entry
/// says (the registry's `read_only_sources`; B8 to B10). `None`: no such source (an agent's rows, or none).
pub fn read_only_source(source: &str) -> Option<wire::ReadOnlySource> {
    ctx()?.0.read().read_only_sources.iter().find(|s| s.source == source).cloned()
}

/// [`read_only_source`], without the caller (an effect) running again when the registry changes.
pub fn read_only_source_untracked(source: &str) -> Option<wire::ReadOnlySource> {
    ctx()?.0.peek().read_only_sources.iter().find(|s| s.source == source).cloned()
}

/// What a Recent source's conversations are called, and whether they can be brought in.
pub fn source_label(source: &str) -> Option<(String, bool)> {
    let c = ctx()?;
    let r = c.0.read();
    r.agents.iter().filter_map(|a| a.sessions.as_ref()).find(|s| s.source == source).map(|s| (s.label.clone(), s.bring_in))
}

thread_local! {
    static INTERNED: RefCell<HashMap<String, &'static str>> = RefCell::new(HashMap::new());
}

/// A colour value as a `&'static str` (the registry's few colours, each kept once).
pub fn intern(s: &str) -> &'static str {
    INTERNED.with(|m| *m.borrow_mut().entry(s.to_owned()).or_insert_with(|| Box::leak(s.to_owned().into_boxed_str())))
}

/// A kind of agent's own colour (the main line), as its icon wears it.
pub fn colour(kind: AgentKind) -> &'static str {
    intern(&look(kind).hex)
}

/// The kind of an agent by its id (our harness's rules name the agent: `harness/builder`). With no entry for it: the
/// first part of its id.
pub fn kind_of_id(id: &str) -> AgentKind {
    ctx().and_then(|c| c.of_id(id)).map(|a| a.kind).unwrap_or_else(|| AgentKind::read(id.split('/').next().unwrap_or(id)))
}

// ---- The page draws every agent from its entry (step 3 of "Agent readers: the existing slots made general") ----
//
// Each function below answers from the entry the Gateway sends (its icon's path data, its image limit, whether it
// shows pages, its memory label). The page's own branches by agent (`legacy_look.rs`, behind `agent-look-from-entry`,
// `sources-from-their-entries`, `pages-from-the-chats-agent` and `agent-slots-branches` off) were removed,
// those flags being on in production (the standard the editor's audit, E31).

/// Path data the page will draw: only path commands, numbers, commas and spaces, under a length limit (audit, 4);
/// never markup or a script.
pub fn safe_path(d: &str) -> bool {
    !d.trim().is_empty() && d.len() <= 1024 && d.trim_start().starts_with(['M', 'm']) && d.chars().all(|c| c.is_ascii_digit() || " ,.-MmLlHhVvCcSsQqTtAaZz".contains(c))
}

/// A colour value the page will draw: `#rgb` or `#rrggbb`.
fn safe_hex(h: &str) -> bool {
    h.strip_prefix('#').is_some_and(|x| (x.len() == 3 || x.len() == 6) && x.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The agent's icon, `s` pixels: from its entry's path data on its own colour (its initial if the path data fails the
/// check, or before the registry arrives, or for what is not an agent here).
pub fn icon(kind: AgentKind, s: String) -> Element {
    let l = look(kind);
    // Its colour token where the theme has it (so it follows the theme as the page's own drawings do), its value else.
    let token = !l.colour.is_empty() && l.colour.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let hex = safe_hex(&l.hex).then(|| if token { format!("var(--color-{}, {})", l.colour, l.hex) } else { l.hex.clone() });
    let initial = l.name.chars().next().unwrap_or('?').to_uppercase().to_string();
    rsx! {
        svg { class: "shrink-0", width: "{s}", height: "{s}", view_box: "0 0 16 16", "aria-hidden": "true", "data-art": if safe_path(&l.path) { "entry" } else { "initial" },
            if let Some(h) = hex.clone() {
                rect { width: "16", height: "16", rx: "4", style: "fill: {h}", "data-hex": "{l.hex}" }
            } else {
                rect { width: "16", height: "16", rx: "4", class: "fill-blue" }
            }
            if safe_path(&l.path) {
                path { d: "{l.path}", fill: "none", class: "stroke-bg", stroke_width: "1.6", stroke_linecap: "round", stroke_linejoin: "round" }
            } else {
                text { x: "8", y: "11.5", "text-anchor": "middle", "font-size": "9", "font-weight": "700", class: "fill-bg", "{initial}" }
            }
        }
    }
}

/// Who a chosen icon's badge names on hover: the agent's name (an agent sharing its kind with others, as our
/// harness's two: "<its short name>: <its name>").
pub fn who(kind: AgentKind, agent: &str) -> String {
    let shared = ctx().is_some_and(|c| c.0.read().agents.iter().filter(|a| a.kind == kind).count() > 1);
    let l = if agent.is_empty() { look(kind) } else { look_of_id(agent, kind) };
    if shared { format!("{}: {}", look(kind).short, l.name) } else { l.name }
}

/// The most an agent takes of one image, in base64 characters, and its name for the words; `None`: no limit.
pub fn image_limit(kind: AgentKind) -> Option<(usize, String)> {
    let n = media(kind)?.image_limit?;
    Some((n as usize, look(kind).name))
}

/// Whether the agent names pages for the Editor to show beside the chat ("show this page").
pub fn shows_pages(kind: AgentKind) -> bool {
    ctx().and_then(|c| c.of_kind(kind)).is_some_and(|a| a.shows_pages)
}

/// The openings of the older page reference read in a kind of agent's replies (B14): its own entry's (none for an
/// agent with no marker, or before the registry arrives).
pub fn page_markers(kind: AgentKind) -> Vec<String> {
    ctx().and_then(|c| c.of_kind(kind)).and_then(|a| a.page_marker).into_iter().collect()
}

/// Who a page chip says showed the page.
pub fn shows_name(kind: AgentKind) -> String {
    look(kind).name
}

/// The agent whose chats the memory keeps under `label` (`codex`, `claude-code`, `pioneer`): the first entry with that
/// label; `None`: the label is shown as it is.
pub fn kind_of_memory_label(label: &str) -> Option<AgentKind> {
    ctx()?.0.read().agents.iter().find(|a| a.memory_label.as_deref() == Some(label)).map(|a| a.kind)
}

/// The agent a Session viewer's header shows for a session the memory keeps under `label`, `chat` being the kind of
/// the Editor chat it shows, if it shows one. A session that is no chat here falls back to [`kind_of_memory_label`].
pub fn viewer_kind(chat: Option<AgentKind>, label: &str) -> Option<AgentKind> {
    chat.or_else(|| kind_of_memory_label(label))
}

/// `unavailable-pane-shows-agent-initial`: a pane whose chat can't be shown draws a
/// plain initial instead of the reviewing agent's icon.
pub const UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL: &str = wire::devflags::UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL;

/// The kind shown where the page knows no agent (a chat that can't be shown, "Not available"). Off: the agent whose
/// chats have Review changes ([`reviewer`]), as production has drawn such a pane (our harness's icon where it is
/// listed). On (`unavailable-pane-shows-agent-initial`): none, so its initial. Asked from outside the page's
/// components too (the pane's stub is made by the page root), so the flag is read from the declared registry.
pub fn no_agent() -> AgentKind {
    if ctx().is_some_and(|c| c.on(UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL)) { AgentKind::of("") } else { reviewer() }
}

/// The agent whose chats have Review changes, for the Review header's icon (the first entry that keeps snapshots).
pub fn reviewer() -> AgentKind {
    ctx().and_then(|c| c.0.read().agents.iter().find(|a| a.reviews).map(|a| a.kind)).unwrap_or(AgentKind::of(""))
}

/// The agent that made a copy of a repository (`made_by`, "Claude Code"): the entry whose past conversations are
/// called that, or whose name it is; `None`: no icon.
pub fn copy_maker(made_by: &str) -> Option<AgentKind> {
    let c = ctx()?;
    let r = c.0.read();
    r.agents.iter().find(|a| a.sessions.as_ref().is_some_and(|s| s.label == made_by) || a.look.as_ref().is_some_and(|l| l.name == made_by)).map(|a| a.kind)
}

/// "A, B and C".
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Distinct names, in the registry's order.
fn distinct(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn name_of(a: &AgentEntry) -> String {
    a.look.as_ref().map(|l| l.name.clone()).unwrap_or_else(|| a.label.clone())
}

fn short_of(a: &AgentEntry) -> String {
    a.look.as_ref().map(|l| l.short.clone()).unwrap_or_else(|| a.label.clone())
}

/// Real external agents only (excludes internal dev test harnesses whose `learns_options` is false).
pub fn external_agents(agents: &[AgentEntry]) -> Vec<AgentEntry> {
    agents.iter().filter(|a| a.learns_options).cloned().collect()
}

/// Whether Settings › Agents lists agents that carry their model on disk (their models are not learned from chats).
pub fn keeps_model_on_disk(agents: &[AgentEntry]) -> bool {
    agents.iter().any(|a| !a.learns_options)
}

/// Settings › Agents' note under the list: the agents on your own logins, and those that carry their model on disk.
pub fn agents_note(agents: &[AgentEntry]) -> String {
    let own = distinct(agents.iter().filter(|a| a.sign_in.is_some()).map(name_of));
    let disk = distinct(agents.iter().filter(|a| !a.learns_options).map(short_of));
    let mut t = "Off only takes an agent out of New chat; its running chats keep running. A folder can set the mode an agent starts in there, in Folders and projects, and that wins.".to_owned();
    if !own.is_empty() {
        t = format!("{} {} run on your own logins", t, and_list(&own));
        t.push(if disk.is_empty() { '.' } else { ';' });
    }
    if !disk.is_empty() {
        t = format!("{t} {}'s agents carry their model on disk, in their checkout.", and_list(&disk));
    }
    t
}

/// Settings › Approvals' note: where each agent keeps its "always" answers, from each entry's own words.
pub fn answers_note(agents: &[AgentEntry]) -> String {
    let mut seen = std::collections::HashSet::new();
    let families: Vec<&AgentEntry> = agents.iter().filter(|a| seen.insert(a.kind)).collect();
    let here = distinct(families.iter().filter(|a| a.rules_here.as_ref().is_none_or(|r| r.source == "host")).map(|a| short_of(a)));
    let mut t = String::new();
    if !here.is_empty() {
        t = format!("Answers given to {} are kept by this host, per folder.", and_list(&here));
    }
    let own: Vec<&&AgentEntry> = families.iter().filter(|a| a.rules_here.as_ref().is_some_and(|r| r.source != "host")).collect();
    for a in &own {
        let says = a.contract.iter().find(|l| l.slot == "rules").map(|l| l.says.clone()).unwrap_or_default();
        let every = a.rules_here.as_ref().is_some_and(|r| r.every_folder);
        t = format!("{t} {} keeps its own in {says}{}.", name_of(a), if every { ", holding in every folder" } else { "" });
    }
    let shared = own.iter().filter(|a| a.rules_here.as_ref().is_some_and(|r| r.shared)).count();
    if shared > 0 {
        t = format!("{t} {} shared with every program on this machine, production included.", if shared == 1 { "That one is" } else { "Those are" });
    }
    t.trim().to_owned()
}

/// Settings › Chat › Pages outside the chat's folder: the two choices' words and the row's note, naming the agents that
/// show pages.
pub fn pages_words(agents: &[AgentEntry]) -> ([(String, String); 2], String) {
    let names = distinct(agents.iter().filter(|a| a.shows_pages).map(name_of));
    let who = if names.is_empty() { "an agent".to_owned() } else { and_list(&names) };
    (
        [
            (format!("Pages {who} named in that chat"), "HTML, 2 MB or less, in your home folder, nothing hidden but the agent's own pages folder, no link leading out".to_owned()),
            (format!("Any HTML page {who} names"), "2 MB or less".to_owned()),
        ],
        format!("which pages {who} shows may open beside the chat; a page in the chat's folder always does"),
    )
}

/// Settings › Memory: what "In the store up to its end" covers: every conversation on disk of the agents whose files
/// are read, and (dev) every chat this app keeps itself.
pub fn caught_up_what(agents: &[AgentEntry], dev: bool) -> String {
    let files = distinct(agents.iter().filter(|a| reads_own_files(a)).map(name_of));
    let own = distinct(agents.iter().filter(|a| sent_from_record(a)).map(short_of));
    let mut t = format!("every {} conversation on disk", and_list(&files));
    if dev && !own.is_empty() {
        t = format!("{t} and every chat of {}", and_list(&own));
    }
    t
}

/// Whether the memory reads `a`'s own conversation files, as its entry declares.
fn reads_own_files(a: &AgentEntry) -> bool {
    a.memory_capture == Some(wire::MemoryCapture::OwnFiles)
}

/// Whether this app sends `a`'s chats from its own record, as its entry declares.
fn sent_from_record(a: &AgentEntry) -> bool {
    a.memory_capture == Some(wire::MemoryCapture::Record) && a.memory_label.is_some()
}

/// Settings › Memory's note with the native harness listed (dev): how the chats this app keeps itself are labelled.
pub fn memory_note_dev(agents: &[AgentEntry]) -> String {
    let mut t = "This app sends every agent's conversations to this instance's store through the memory's own client, labelled by agent; a piece already in the store is not stored twice.".to_owned();
    let own: Vec<&AgentEntry> = agents.iter().filter(|a| sent_from_record(a)).collect();
    for label in distinct(own.iter().filter_map(|a| a.memory_label.clone())) {
        let names: Vec<String> = own.iter().filter(|a| a.memory_label.as_deref() == Some(label.as_str())).map(|a| a.label.clone()).collect();
        let as_ = names.iter().map(|n| format!("{n}__chat-…")).collect::<Vec<_>>().join(" or ");
        t = format!("{t} The chats of {} are labelled {label}, as {as_}.", and_list(&names));
    }
    t
}

#[cfg(test)]
mod flag_tests {
    /// Outside the page (no registry declared), every development flag is off, as before the registry arrives.
    #[test]
    fn every_flag_is_off_outside_the_page() {
        assert!(!super::on(wire::devflags::MAIL_SIGNED_BY_ITS_MAILBOX));
        assert!(!super::on(super::UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL));
    }

    /// An entry's icon is drawn only from path data (audit, 4): commands, numbers, commas and spaces, under a length
    /// limit; markup, a script or anything else draws the initial instead.
    #[test]
    fn only_path_data_is_drawn() {
        use super::safe_path;
        assert!(safe_path("M8 3.3v9.4M3.3 8h9.4M4.7 4.7l6.6 6.6M11.3 4.7l-6.6 6.6"));
        assert!(safe_path("M4.4 12.2V8.1a3.6 3.6 0 0 1 7.2 0v4.1"));
        assert!(safe_path("M8 3.3 12.1 5.65v4.7L8 12.7 3.9 10.35v-4.7ZM8 7.3a.7.7 0 1 0 0 1.4.7.7 0 1 0 0-1.4Z"));
        for bad in ["", "   ", "L1 1", "M1 1\"/><script>x</script>", "M1 1 url(#x)", "M1e3 1", &format!("M{}", "1 ".repeat(600))] {
            assert!(!safe_path(bad), "{bad:?}");
        }
    }

    /// Outside the page (no registry, so no entry), the page knows no agent of its own: every answer is the plain
    /// fallback, never a branch naming an agent (the page's own branches went with `agent-look-from-entry`).
    #[test]
    fn with_no_entry_the_page_names_no_agent() {
        use wire::AgentKind;
        let k = AgentKind::of;
        assert_eq!(super::who(k("claude"), ""), "claude");
        assert_eq!(super::image_limit(k("claude")), None);
        assert!(!super::shows_pages(k("codex")));
        assert!(super::page_markers(k("codex")).is_empty());
        assert_eq!(super::permission_meta_of("claude"), None);
        assert_eq!(super::read_only_source("zed"), None);
        assert_eq!(super::kind_of_memory_label("claude-code"), None);
        assert_eq!(super::viewer_kind(None, "codex"), None);
        assert_eq!(super::kind_of_id("harness/builder"), AgentKind::read("harness"));
        // No registry: no reviewing agent either, so its initial with the flag off too.
        assert_eq!(super::no_agent(), k(""));
        assert_eq!(super::copy_maker("Claude Code"), None);
    }

    /// An entry for a test page: `history` its history slot's offer, `capture` its declared route (sent with
    /// `declared`).
    fn entry(id: &str, kind: &'static str, label: &str, history: bool, capture: Option<wire::MemoryCapture>, declared: bool) -> wire::AgentEntry {
        use wire::{AgentEntry, AgentId, AgentKind, Availability, SlotLine};
        AgentEntry {
            id: AgentId(id.into()),
            kind: AgentKind::of(kind),
            label: id.rsplit('/').next().unwrap().into(),
            availability: Availability::Ready,
            modes: vec![],
            sign_in: None,
            source: None,
            models: vec![],
            efforts: vec![],
            look: None,
            contract: vec![SlotLine { slot: "history".into(), name: "Reading without starting".into(), offered: history, says: String::new(), fault: None }],
            media: None,
            preset_modes: false,
            learns_options: true,
            reviews: false,
            rules_here: None,
            sessions: None,
            folder: None,
            guide: None,
            shows_pages: false,
            mcp_bounded_approval: false,
            memory_label: Some(label.into()),
            permission_meta: None,
            page_marker: None,
            memory_capture: if declared { capture } else { None },
            version_unread: None,
            observed_capabilities: None,
            declared_protocol: None,
        }
    }

    /// Today's four agents as the Gateway sends them (`declared`: with `agents-declare-route-and-label` on).
    fn agents(declared: bool) -> Vec<wire::AgentEntry> {
        use wire::MemoryCapture;
        vec![
            entry("claude", "claude", "claude-code", true, Some(MemoryCapture::OwnFiles), declared),
            entry("codex", "codex", "codex", true, Some(MemoryCapture::OwnFiles), declared),
            entry("harness/builder", "harness", "pioneer", false, Some(MemoryCapture::Record), declared),
            entry("antigravity", "antigravity", "antigravity", false, Some(MemoryCapture::Record), declared),
        ]
    }

    /// The Session viewer's agent is the chat's own (an Antigravity chat under `pioneer` is Antigravity's), and a
    /// session that is no chat here falls back to its label.
    #[test]
    fn the_viewer_shows_the_chats_own_agent() {
        use dioxus::prelude::*;
        use wire::AgentKind;
        thread_local!(static GOT: std::cell::RefCell<Vec<Option<AgentKind>>> = const { std::cell::RefCell::new(Vec::new()) });
        fn page() -> Element {
            let registry = use_signal(move || wire::Registry { agents: agents(true), ..Default::default() });
            use_context_provider(|| super::AgentsCtx(registry.into()));
            rsx! { Probe {} }
        }
        #[component]
        fn Probe() -> Element {
            let k = AgentKind::of;
            GOT.with(|g| g.borrow_mut().extend([super::viewer_kind(Some(k("antigravity")), "pioneer"), super::viewer_kind(None, "codex"), super::viewer_kind(None, "pioneer")]));
            rsx! {}
        }
        let k = |s| Some(AgentKind::of(s));
        GOT.with(|g| g.borrow_mut().clear());
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        assert_eq!(GOT.with(|g| g.borrow().clone()), vec![k("antigravity"), k("codex"), k("harness")]);
    }

    /// Settings › Memory reads how each agent's chats reach the memory from what its entry declares.
    #[test]
    fn the_memory_note_reads_the_declared_route() {
        use dioxus::prelude::*;
        thread_local!(static GOT: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) });
        fn page() -> Element {
            let registry = use_signal(move || wire::Registry { agents: agents(true), ..Default::default() });
            use_context_provider(|| super::AgentsCtx(registry.into()));
            rsx! { Probe {} }
        }
        #[component]
        fn Probe() -> Element {
            let all = super::all();
            GOT.with(|g| g.borrow_mut().push((super::caught_up_what(&all, true), super::memory_note_dev(&all))));
            rsx! {}
        }
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        let got = GOT.with(|g| g.borrow().clone());
        assert_eq!(got.len(), 1);
        assert!(got[0].0.contains("claude and codex") && got[0].0.contains("every chat of builder and antigravity"), "{:?}", got[0].0);
    }

    /// Audit E28, the page's part: a chat reads the permission extension its own agent's entry names, and a chat
    /// of an agent whose entry names none reads none (another entry's key is not its). (The page's own key for every chat,
    /// with `agent-slots-branches` off, went with `legacy_look.rs`, E31.)
    #[test]
    fn a_chat_reads_only_its_own_agents_permission_extension() {
        use dioxus::prelude::*;
        thread_local!(static GOT: std::cell::RefCell<Vec<[Option<String>; 3]>> = const { std::cell::RefCell::new(Vec::new()) });
        fn entry(id: &'static str, meta: Option<&str>) -> wire::AgentEntry {
            wire::AgentEntry {
                id: wire::AgentId(id.into()),
                kind: wire::AgentKind::of(id),
                label: id.into(),
                availability: wire::Availability::Ready,
                modes: vec![],
                sign_in: None,
                source: None,
                models: vec![],
                efforts: vec![],
                look: None,
                contract: vec![],
                media: None,
                preset_modes: false,
                learns_options: true,
                reviews: false,
                rules_here: None,
                sessions: None,
                folder: None,
                guide: None,
                shows_pages: false,
                mcp_bounded_approval: false,
                memory_label: None,
                permission_meta: meta.map(str::to_owned),
                page_marker: None,
                memory_capture: None,
                version_unread: None,
                observed_capabilities: None,
                declared_protocol: None,
            }
        }
        fn page() -> Element {
            let registry = use_signal(move || wire::Registry {
                agents: vec![entry("owner", Some("own-ext")), entry("other", None)],
                ..Default::default()
            });
            use_context_provider(|| super::AgentsCtx(registry.into()));
            rsx! { Probe {} }
        }
        #[component]
        fn Probe() -> Element {
            GOT.with(|g| g.borrow_mut().push([super::permission_meta_of("owner"), super::permission_meta_of("other"), super::permission_meta_of("gone")]));
            rsx! {}
        }
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        let got = GOT.with(|g| g.borrow().clone());
        assert_eq!(got[0], [Some("own-ext".to_owned()), None, None]);
    }

    #[test]
    fn mcp_bounded_approval_reads_from_registry_entry() {
        use dioxus::prelude::*;
        thread_local!(static GOT: std::cell::RefCell<Vec<[bool; 3]>> = const { std::cell::RefCell::new(Vec::new()) });
        fn make(id: &'static str, bounded: bool) -> wire::AgentEntry {
            let mut e = entry(id, id, id, false, None, false);
            e.mcp_bounded_approval = bounded;
            e
        }
        fn page() -> Element {
            let registry = use_signal(move || wire::Registry {
                agents: vec![make("bounded", true), make("plain", false)],
                ..Default::default()
            });
            use_context_provider(|| super::AgentsCtx(registry.into()));
            rsx! { Probe {} }
        }
        #[component]
        fn Probe() -> Element {
            GOT.with(|g| {
                g.borrow_mut().push([
                    super::mcp_bounded_approval_of("bounded"),
                    super::mcp_bounded_approval_of("plain"),
                    super::mcp_bounded_approval_of("missing"),
                ])
            });
            rsx! {}
        }
        GOT.with(|g| g.borrow_mut().clear());
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        assert_eq!(GOT.with(|g| g.borrow().clone()), vec![[true, false, false]]);
    }

    /// `unavailable-pane-shows-agent-initial`: a "Not available" pane's kind is the reviewing agent's with
    /// the flag off (our harness's, as production draws it), and none (its initial) with it on; the same whether asked
    /// inside the page's components or from outside them (the page root makes the stub), the page having declared its
    /// registry.
    #[test]
    fn a_pane_that_cant_be_shown_takes_the_reviewers_kind_unless_the_flag_is_on() {
        use dioxus::prelude::*;
        use wire::AgentKind;
        thread_local!(static GOT: std::cell::RefCell<Vec<AgentKind>> = const { std::cell::RefCell::new(Vec::new()) });
        fn page(on: bool) -> Element {
            let names: Vec<&str> = if on { vec![super::UNAVAILABLE_PANE_SHOWS_AGENT_INITIAL] } else { vec![] };
            let registry = use_signal(move || {
                let mut agents = agents(true);
                agents.iter_mut().for_each(|a| a.reviews = a.kind == AgentKind::of("harness"));
                wire::Registry { dev_flags: wire::DevFlags::parse(names).0, agents, ..Default::default() }
            });
            use_context_provider(|| super::declare(super::AgentsCtx(registry.into())));
            GOT.with(|g| g.borrow_mut().push(super::no_agent()));
            rsx! { Probe {} }
        }
        #[component]
        fn Probe() -> Element {
            GOT.with(|g| g.borrow_mut().push(super::no_agent()));
            rsx! {}
        }
        for (on, want) in [(false, AgentKind::of("harness")), (true, AgentKind::of(""))] {
            GOT.with(|g| g.borrow_mut().clear());
            let mut dom = if on { VirtualDom::new(|| page(true)) } else { VirtualDom::new(|| page(false)) };
            dom.rebuild_in_place();
            // Outside any component: the declared registry.
            let outside = super::no_agent();
            assert_eq!(GOT.with(|g| g.borrow().clone()), vec![want, want], "flag {on}, in the page");
            assert_eq!(outside, want, "flag {on}, outside the page's components");
        }
        super::DECLARED.with(|d| d.set(None));
    }

    #[test]
    fn lists_read_as_words() {
        let s = |v: &[&str]| super::and_list(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!((s(&[]), s(&["Codex"]), s(&["Codex", "Claude"]), s(&["A", "B", "C"])), ("".into(), "Codex".into(), "Codex and Claude".into(), "A, B and C".into()));
    }
}

// ---- Each agent's branches answered by its entry (step 6 of "Agent readers: the existing slots made general") ----

/// The key of the chat's own agent's extension on a permission request's `_meta` that says what an "always" answer
/// covers (tool, category, command): its entry's (`agent`, the chat's agent id), none for an agent whose entry names none
/// (every entry's key used to be read on every agent's request).
pub fn permission_meta_of(agent: &str) -> Option<String> {
    ctx().and_then(|c| c.of_id(agent)).and_then(|a| a.permission_meta)
}

/// Whether permission approvals for `agent` are subject to a bounded MCP tool timeout, as declared in its manifest.
pub fn mcp_bounded_approval_of(agent: &str) -> bool {
    ctx().and_then(|c| c.of_id(agent)).is_some_and(|a| a.mcp_bounded_approval)
}
