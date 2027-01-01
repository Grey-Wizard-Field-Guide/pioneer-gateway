//! The standalone page: mounts `ChatPage` and feeds it from the host's WebSocket.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use chat::{
    ChatIntent, ChatPage, LinkState, SessionLog,
    dictation::{FastMic, FastMicEngine, LevelFrame, Mic, PendingStopFlush},
    link::{HostLink, LinkEvent},
    links::{FileLinks, Resolved, browser_shows, file_url},
    model::Dictation,
    wire::{
        Folders, HistoryPage, HistoryRequest, HostToPage, PageToHost, Registry, ResolvedPaths, Review,
        ReviewDecide, SessionEntry, SessionState, Sessions, SetStartMode, StartSession,
        acp::v1::{
            CancelNotification, ContentBlock, PromptRequest, PromptResponse, RequestId, RequestPermissionOutcome,
            RequestPermissionResponse, SelectedPermissionOutcome, SessionConfigValueId, SessionId,
            SetSessionConfigOptionRequest, SetSessionModeRequest,
        },
        seq_of,
    },
};
use dioxus::prelude::*;
use futures::{StreamExt, channel::mpsc};

const TAILWIND: Asset = asset!("/assets/tailwind.css");
const FAVICON: Asset = asset!("/assets/favicon.svg");
const FAVICON_ICO: Asset = asset!("/assets/favicon.ico");
const APPLE_TOUCH_ICON: Asset = asset!("/assets/apple-touch-icon.png");
const SAFESHARE_JS: Asset = asset!("/assets/safeshare.js");

/// Events per history page (rule 6: one page per fetch, never the whole session).
const PAGE: u32 = 400;

fn main() {
    dioxus::launch(App);
}

/// What a request this page sent is waiting for.
enum Waiting {
    Prompt(SessionId),
    Start,
    Review,
    Resolve(String),
    History(SessionId, Hist),
    Dirs(u64),
    CreateDir(u64),
    /// A shut-down chat starting again: opened once its agent runs.
    Resume(SessionId),
    /// A fork of this chat: its entry, opened in a new pane beside the original's once its
    /// agent runs (the original's pane is never replaced).
    Fork(SessionId),
    /// A page of Recent from this offset.
    /// The offset, and the filter generation it was asked under.
    Recent(u32, u32),
    /// A conversation brought in from the machine: opened once it runs here.
    Import,
    /// A conversation brought in shut down ("Add to this project").
    BringIn,
    /// A read-only conversation's messages.
    ReadOnly(chat::wire::RecentRow),
    /// A read-only conversation a restored pane shows (after a reload): drawn there, not opened.
    ReadOnlyRestore(SessionId),
    /// The conversations in the Folders list's folders.
    FolderRows,
    /// A chat being rewound: once it is, the message (its words and what it carries) goes.
    Rewind(SessionId, u64, String, Vec<ContentBlock>),
    /// Open…'s "On this machine" for this query.
    Found(String),
    /// A `host/git` answer, for the widget that asked.
    Git(futures::channel::oneshot::Sender<Result<serde_json::Value, String>>),
    /// A `host/memory` answer, for the Session viewer that asked.
    Memory(futures::channel::oneshot::Sender<Result<serde_json::Value, String>>),
    /// A `host/mail` answer, for the part of the mail view that asked.
    Mail(futures::channel::oneshot::Sender<Result<serde_json::Value, String>>),
    /// A settings change: refused (stale), it is said in Settings.
    Settings,
    /// A config option change (model, effort, mode) for a specific chat: errors surface inline in its composer.
    SetConfigOption(SessionId),
    Other,
}

enum Hist {
    Newest,
    Older,
    Rehydrate(u64),
    /// What was recorded while the page was away (it connected again), from where its log got to.
    CatchUp,
}

/// How many events one catch-up asks for; a longer gap asks again from where the page got to.
const CATCH_UP: u32 = 2000;

/// The chats this window shows: every pane's chat in its open tab, none while the window is
/// hidden; told to the host whenever that changes and again on every connect (`host/showing_chats`).
#[derive(Default)]
struct Showing {
    panes: RefCell<Vec<String>>,
    sent: RefCell<Option<Vec<String>>>,
}

impl Showing {
    fn hidden() -> bool {
        web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Hidden)
    }

    /// Tell the host if what this window shows changed (`again`: tell it anyway, a new connection).
    fn tell(&self, out: &Out, again: bool) {
        let now = if Self::hidden() { Vec::new() } else { self.panes.borrow().clone() };
        if again || self.sent.borrow().as_ref() != Some(&now) {
            *self.sent.borrow_mut() = Some(now.clone());
            out.send(&PageToHost::ShowingChats { sessions: now });
        }
    }
}

/// The page's way out: the socket, request ids and what each request waits for.
#[derive(Clone)]
struct Out {
    link: Option<Rc<HostLink>>,
    next: Rc<Cell<i64>>,
    waiting: Rc<RefCell<HashMap<RequestId, Waiting>>>,
}

impl Out {
    fn id(&self) -> RequestId {
        let n = self.next.get();
        self.next.set(n + 1);
        RequestId::Number(n)
    }

    fn request(&self, w: Waiting, make: impl FnOnce(RequestId) -> PageToHost) {
        let Some(link) = &self.link else { return };
        let id = self.id();
        self.waiting.borrow_mut().insert(id.clone(), w);
        link.send(&make(id));
    }

    fn send(&self, m: &PageToHost) {
        if let Some(link) = &self.link {
            link.send(m);
        }
    }

    /// A prompt: its text, then what it carries (images, files, `@` references).
    fn prompt(&self, log: SessionLog, text: String, extra: Vec<ContentBlock>) {
        let entry = log.entry.peek().clone();
        let atts = extra.iter().filter_map(|b| chat::model::att_of(b, &text)).collect();
        log.push_user_with(text.clone(), atts);
        let mut blocks = vec![ContentBlock::from(text)];
        blocks.extend(extra);
        let sid = entry.session_id.clone();
        self.request(Waiting::Prompt(sid.clone()), |id| PageToHost::Prompt { id, request: PromptRequest::new(sid, blocks) });
    }

    fn history(&self, sid: &SessionId, hist: Hist, before: Option<u64>, from: Option<u64>, limit: u32) {
        let request = HistoryRequest { session_id: sid.0.to_string(), before, from, limit };
        self.request(Waiting::History(sid.clone(), hist), |id| PageToHost::History { id, request });
    }
}

/// A browser notification, if the person allowed them; only when the page is out of sight or the
/// session is not the one shown.
fn notify(title: &str, body: &str) {
    use web_sys::{Notification, NotificationOptions, NotificationPermission};
    if Notification::permission() != NotificationPermission::Granted {
        return;
    }
    let o = NotificationOptions::new();
    o.set_body(body);
    let _ = Notification::new_with_options(title, &o);
}

#[component]
fn App() -> Element {
    // Safe-Share: a window that was on before a reload is masked from its first frame.
    use_hook(chat::safeshare::boot);
    let mut registry = use_signal(Registry::default);
    let mut sessions = use_signal(Sessions::default);
    let mut folders = use_signal(Folders::default);
    // The app-wide settings and the host's facts; and whether folds are kept per chat.
    let mut settings = use_signal(chat::wire::SettingsState::default);
    // Changes of the Editor-only settings waiting on a person's Allow.
    let mut pending = use_signal(Vec::<chat::wire::PendingChange>::new);
    // Mail: the mailboxes, what waits and is held, the grants; which panes show the mail view.
    let mut mail_state = use_signal(chat::wire::mail::MailState::default);
    let mail_views = use_signal(std::collections::HashSet::<String>::new);
    use_context_provider(|| chat::components::mail::MailCtx { state: mail_state.into(), views: mail_views });
    // Project services: every project's, as the host last told; the row a card opens.
    let mut services_state = use_signal(chat::wire::ServicesState::default);
    // Pioneer's permission overrides (`pioneer-permission-overrides`), as the host last sent them; whether any came yet.
    let mut perms = use_signal(chat::wire::perms::Permissions::default);
    let mut perms_seen = use_signal(|| false);
    let services_focus = use_signal(|| None::<String>);
    use_context_provider(|| chat::components::services::ServicesCtx { state: services_state.into(), focus: services_focus });
    let mut keep_folds = use_signal(|| true);
    let mut open = use_signal(|| None::<SessionLog>);
    let mut subagent = use_signal(|| None::<SessionLog>);
    let mut review = use_signal(|| None::<Review>);
    let mut link_state = use_signal(|| LinkState::Connecting);
    let mut notice = use_signal(|| None::<String>);
    let mut dictation = use_signal(Dictation::default);
    // The folder browser: the latest listing, and the number of the latest request (older answers are dropped).
    let mut dirs = use_signal(|| None::<chat::wire::DirListing>);
    let mut dirs_create_err = use_signal(|| None::<String>);
    let mut dirs_create_ok = use_signal(|| 0u64);
    let mut dirs_create_busy = use_signal(|| false);
    use_context_provider(|| chat::components::DirsCreateCtx {
        error: dirs_create_err,
        ok_tick: dirs_create_ok,
        busy: dirs_create_busy,
    });
    // Every chat's log the page holds, for the panes; and the saved workspace from the host.
    let mut log_index = use_signal(HashMap::<SessionId, SessionLog>::new);
    let mut workspace = use_signal(|| None::<chat::wire::Workspace>);
    // Counts every "show this chat", even the same chat again (the page places it in a pane).
    let mut open_tick = use_signal(|| 0u64);
    // The chat the chat being opened was forked from: the page opens the fork in a new pane
    // beside the one showing it, never in its place.
    let mut open_beside = use_signal(|| None::<SessionId>);
    // Recent across the machine, paged in; the offset being fetched, if any.
    let mut recent = use_signal(|| None::<chat::wire::RecentPage>);
    // The machine's conversations in the folders the Folders list shows.
    let mut folder_rows = use_signal(|| None::<chat::wire::RecentPage>);
    // Open…'s conversations on this machine, for the last query asked.
    let mut found = use_signal(|| None::<chat::wire::RecentPage>);
    let found_query: Rc<RefCell<String>> = use_hook(|| Rc::new(RefCell::new(String::new())));
    let recent_loading = use_hook(|| Rc::new(Cell::new(None::<u32>)));
    // Whether the host's list of chats has come (a restored pane waits for it), and the read-only
    // conversations being read again for restored panes.
    let sessions_seen = use_hook(|| Rc::new(Cell::new(false)));
    let restoring = use_hook(|| Rc::new(RefCell::new(std::collections::HashSet::<SessionId>::new())));
    // Sub-agents shown in a pane of their own, read-only (their record may be missing).
    let sub_views = use_hook(|| Rc::new(RefCell::new(std::collections::HashSet::<SessionId>::new())));
    // Recent's search and toggle as last asked, and a generation bumped when they change, so a page
    // for an older search is dropped.
    let recent_filter = use_hook(|| Rc::new(RefCell::new((String::new(), None::<Vec<String>>, None::<chat::wire::AgentKind>))));
    let recent_gen = use_hook(|| Rc::new(Cell::new(0u32)));
    let dirs_asked = use_hook(|| Rc::new(Cell::new(0u64)));
    // Every session's log this page has seen (sub-agents' too), by session id.
    let logs = use_hook(|| Rc::new(RefCell::new(HashMap::<SessionId, SessionLog>::new())));
    let mic: Rc<RefCell<Option<Mic>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let fast_engine: Rc<RefCell<FastMicEngine>> = use_hook(|| Rc::new(RefCell::new(FastMicEngine::default())));
    let fast_mic: Rc<RefCell<Option<FastMic>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let pending_stop_flush: Rc<RefCell<Option<PendingStopFlush>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let flush_seq: Rc<Cell<u64>> = use_hook(|| Rc::new(Cell::new(0)));
    let dictation_id = use_hook(|| Rc::new(Cell::new(0u32)));
    // Per-session FIFO voice dictation queue (`dictation-queue`).
    let dictation_queues: Rc<RefCell<chat::dictation_queue::DictationQueues>> = use_hook(|| Rc::new(RefCell::new(chat::dictation_queue::DictationQueues::new())));
    // Per-field FIFO voice dictation queue (`dictation-everywhere`).
    let field_dictation_queues: Rc<RefCell<chat::field_dictation::FieldDictationQueues>> = use_hook(|| Rc::new(RefCell::new(chat::field_dictation::FieldDictationQueues::new())));
    let mut field_dict_ui = use_signal(chat::field_dictation::FieldDictationUiState::default);
    use_context_provider(|| chat::components::text_input::FieldDictationUiSignal(field_dict_ui));
    // The dictation last stopped by a release (not Esc) before its microphone opened (`mic-opened-too-late`).
    let stopped_released = use_hook(|| Rc::new(Cell::new(None::<u32>)));
    // Notifications are asked for on the person's first action, never on load.
    let asked_notifications = use_hook(|| Rc::new(Cell::new(false)));

    // This browser window's id (its tabs and layouts are its own), the projects as the host last
    // sent them (changes go as operations against these), the layout last saved, and every
    // chat's queue as the host holds it.
    let window_id = use_hook(chat::link::window_id);
    let host_projects = use_hook(|| Rc::new(RefCell::new(None::<Vec<chat::wire::Project>>)));
    let saved_layout = use_hook(|| Rc::new(RefCell::new(None::<(Vec<chat::wire::WorkspaceTab>, String)>)));
    let showing = use_hook(|| Rc::new(Showing::default()));
    let queues = use_hook(|| Rc::new(RefCell::new(HashMap::<String, (Vec<chat::wire::Queued>, Vec<chat::wire::InflightSteer>)>::new())));
    // Chats whose turn runs, and whether it is held open only by its background agents.
    let running = use_hook(|| Rc::new(RefCell::new(HashMap::<String, bool>::new())));
    // Permission requests waiting on the person, by chat: a log made later (after a reload, or a
    // chat opened in this tab after another asked) gets them once its history is in.
    type Gates = HashMap<SessionId, Vec<(RequestId, chat::wire::acp::v1::RequestPermissionRequest)>>;
    let gates = use_hook(|| Rc::new(RefCell::new(Gates::new())));
    let mut tray_gates = use_signal(Vec::<chat::components::TrayGate>::new);
    use_context_provider(|| chat::components::TrayGatesCtx(tray_gates.into()));
    let mut ws_epoch = use_signal(|| 0u64);
    use_context_provider(|| chat::components::WorkspaceEpoch(ws_epoch.into()));
    let (out, events) = use_hook(|| {
        let (tx, rx) = mpsc::unbounded();
        let link = HostLink::connect(tx, &window_id).ok().map(Rc::new);
        let out = Out { link, next: Rc::new(Cell::new(1)), waiting: Rc::default() };
        (out, Rc::new(RefCell::new(Some(rx))))
    });
    // Safe-Share: this window's switch goes to the Gateway with the window's id, kept beside its layout.
    use_hook({
        let (out, window) = (out.clone(), window_id.clone());
        move || chat::safeshare::set_sender(Rc::new(move |on| out.send(&PageToHost::SetSafeShare(chat::wire::SetSafeShare { window: window.clone(), on }))))
    });

    // "Allow this change?": the pending changes, a person's answer with its token, an expired one put away.
    {
        let (out_a, out_d) = (out.clone(), out.clone());
        let inline_open = use_signal(|| 0u32);
        let answer = use_callback(move |(pending, token, allow): (String, String, bool)| {
            out_a.request(Waiting::Settings, |id| PageToHost::AnswerChange { id, request: chat::wire::AnswerChange { pending, token, allow } });
        });
        let dismiss = use_callback(move |pending: String| out_d.send(&PageToHost::DismissChange { pending }));
        use_context_provider(|| chat::components::confirm::ConfirmCtx { pending: pending.into(), inline_open, answer, dismiss });
    }
    // Settings › Permissions and the accept-all chip change Pioneer's overrides through this.
    {
        let out = out.clone();
        // Answered as a Settings change: held for Allow ("Allow this change?"), or refused with why (Settings shows it).
        let send = use_callback(move |op: chat::wire::perms::PermissionsOp| out.request(Waiting::Settings, |id| PageToHost::Permissions { id, op }));
        let focus = use_signal(|| None);
        use_context_provider(|| chat::perms::PermsCtx { state: perms.into(), send, focus });
    }

    // File links: components ask about paths while rendering; this batches the questions into one
    // `host/resolve_paths` per session, and the answers land in the cache they read.
    let mut path_cache = use_signal(HashMap::<(String, String), Resolved>::new);
    let resolve_out = out.clone();
    let ask = use_coroutine(move |mut rx: UnboundedReceiver<(String, String)>| {
        let out = resolve_out.clone();
        async move {
            while let Some(first) = rx.next().await {
                let mut batch: HashMap<String, Vec<String>> = HashMap::new();
                batch.entry(first.0).or_default().push(first.1);
                while let Ok((s, p)) = rx.try_recv() {
                    batch.entry(s).or_default().push(p);
                }
                for (session_id, paths) in batch {
                    out.request(Waiting::Resolve(session_id.clone()), |id| PageToHost::ResolvePaths { id, session_id, paths });
                }
            }
        }
    });
    let file_links = use_context_provider(|| FileLinks::new(path_cache, ask));
    // The Git and Code widgets ask the host through this.
    {
        let out = out.clone();
        use_context_provider(move || chat::components::widgets::GitCall(Rc::new(move |request| {
            let (tx, rx) = futures::channel::oneshot::channel();
            // No socket, no question: the widget hears so at once rather than waiting forever.
            if out.link.as_ref().is_some_and(|l| l.is_open()) {
                out.request(Waiting::Git(tx), |id| PageToHost::Git { id, request });
            } else {
                let _ = tx.send(Err("not connected to the host".into()));
            }
            rx
        })));
    }

    // The Session viewer asks the memory through this.
    {
        let out = out.clone();
        use_context_provider(move || chat::components::dt_viewer::MemoryCall(Rc::new(move |request| {
            let (tx, rx) = futures::channel::oneshot::channel();
            if out.link.as_ref().is_some_and(|l| l.is_open()) {
                out.request(Waiting::Memory(tx), |id| PageToHost::Memory { id, request });
            } else {
                let _ = tx.send(Err("not connected to the host".into()));
            }
            rx
        })));
    }

    // Settings › Memory on-demand pass, cleanup, and status calls.
    {
        let out = out.clone();
        use_context_provider(move || chat::components::settings::MemoryActionCall(Rc::new(move |action| {
            let (tx, rx) = futures::channel::oneshot::channel();
            if out.link.as_ref().is_some_and(|l| l.is_open()) {
                out.request(Waiting::Memory(tx), |id| PageToHost::MemoryAction { id, action });
            } else {
                let _ = tx.send(Err("not connected to the host".into()));
            }
            rx
        })));
    }

    // The icon picker sets a chat's icon through this, and hears the host's answer (a
    // refusal says why). Answered as the Git widgets' questions are.
    {
        let out = out.clone();
        use_context_provider(move || chat::components::icon_picker::IconCall(Rc::new(move |session_id: String, icon| {
            let (tx, rx) = futures::channel::oneshot::channel();
            if out.link.as_ref().is_some_and(|l| l.is_open()) {
                out.request(Waiting::Git(tx), |id| PageToHost::SetIcon { id, session_id, icon });
            } else {
                let _ = tx.send(Err("not connected to the host".into()));
            }
            rx
        })));
    }

    // The mail view and dialog ask the host through this.
    {
        let out = out.clone();
        use_context_provider(move || chat::components::mail::MailCall(Rc::new(move |op| {
            let (tx, rx) = futures::channel::oneshot::channel();
            if out.link.as_ref().is_some_and(|l| l.is_open()) {
                out.request(Waiting::Mail(tx), |id| PageToHost::Mail { id, op });
            } else {
                let _ = tx.send(Err("not connected to the host".into()));
            }
            rx
        })));
    }

    // A new log starts with what the host has said about its chat: its queue, and a running turn.
    let seed_log = {
        let (queues, running) = (queues.clone(), running.clone());
        Rc::new(move |log: SessionLog| {
            let sid = log.entry.peek().session_id.0.to_string();
            if let Some((q, inflight)) = queues.borrow().get(&sid) {
                log.set_queue(q);
                log.set_inflight_steers(inflight);
            }
            if let Some(held) = running.borrow().get(&sid).copied() {
                log.turn_running();
                log.set_held(held);
            }
        })
    };

    // Another tab of this browser folded or unfolded a card, or typed in a chat's box: the storage
    // event carries it here.
    {
        let logs = logs.clone();
        use_hook(move || {
            use wasm_bindgen::{JsCast, closure::Closure};
            let on_storage = Closure::<dyn FnMut(web_sys::StorageEvent)>::new(move |e: web_sys::StorageEvent| {
                let Some(key) = e.key() else { return };
                // A chat's unsent message, typed in another window.
                if let Some(sid) = key.strip_prefix("agent-chat.draft.") {
                    let d = chat::drafts::Draft::from_json(&e.new_value().unwrap_or_default());
                    if let Some(log) = logs.borrow().get(&SessionId::new(sid.to_owned())) {
                        log.replace_draft(d);
                    }
                    return;
                }
                let Some(sid) = key.strip_prefix("agent-chat.folds.") else { return };
                let folds = chat::folds::Folds::from_json(&e.new_value().unwrap_or_default());
                if let Some(log) = logs.borrow().get(&SessionId::new(sid.to_owned())) {
                    log.replace_folds(folds);
                }
            });
            if let Some(w) = web_sys::window() {
                let _ = w.add_event_listener_with_callback("storage", on_storage.as_ref().unchecked_ref());
            }
            on_storage.forget();
        });
    }

    // A log for a session (and its history from the host) the first time it is needed.
    let ensure_log = {
        let (logs, out, seed_log) = (logs.clone(), out.clone(), seed_log.clone());
        Rc::new(move |entry: &SessionEntry| -> SessionLog {
            if let Some(l) = logs.borrow().get(&entry.session_id) {
                return *l;
            }
            let log = SessionLog::new(entry.clone()).with_keep(keep_folds);
            seed_log(log);
            logs.borrow_mut().insert(entry.session_id.clone(), log);
            let mut li = log_index;
            li.write().insert(entry.session_id.clone(), log);
            let mut asked = log.history_asked;
            asked.set(true);
            let mut aw = log.awaiting_history;
            aw.set(true);
            out.history(&entry.session_id, Hist::Newest, None, None, PAGE);
            log
        })
    };

    // A sub-agent announced in a parent's log gets a log of its own, with its history.
    let adopt = {
        let (logs, out) = (logs.clone(), out.clone());
        Rc::new(move |parent: SessionLog, child_id: SessionId, title: String, fetch: bool| {
            // Already made for a pane of its own (a sub-agent opened before its parent's log): the
            // parent's card takes the same log.
            let known = logs.borrow().get(&child_id).copied();
            if let Some(existing) = known {
                if !parent.children.peek().contains_key(child_id.0.as_ref()) {
                    parent.adopt(existing);
                }
                return;
            }
            let mut entry = parent.entry.peek().clone();
            entry.session_id = child_id.clone();
            entry.title = Some(title);
            entry.modes = None;
            entry.config_options = None;
            entry.subagents = vec![];
            entry.commands = vec![];
            let child = SessionLog::new(entry).with_keep(keep_folds);
            logs.borrow_mut().insert(child_id.clone(), child);
            parent.adopt(child);
            if fetch {
                let mut aw = child.awaiting_history;
                aw.set(true);
                out.history(&child_id, Hist::Newest, None, None, PAGE);
            }
        })
    };

    // Dictation levels from the microphone's callback, applied here.
    let (level_tx, level_rx) = use_hook(|| {
        let (tx, rx) = mpsc::unbounded::<LevelFrame>();
        (tx, Rc::new(RefCell::new(Some(rx))))
    });
    use_future(move || {
        let level_rx = level_rx.clone();
        async move {
            let Some(mut rx) = level_rx.borrow_mut().take() else { return };
            while let Some(frame) = rx.next().await {
                if dictation.peek().listening && dictation.peek().generation == frame.generation {
                    let mut w = dictation.write();
                    w.level = frame.level;
                    if !w.receiving_audio {
                        w.receiving_audio = true;
                        w.asking = false;
                        w.slow_open = false;
                    }
                }
            }
        }
    });

    // The live path: every socket event is applied as it arrives.
    let (logs_rx, out_rx, adopt_rx) = (logs.clone(), out.clone(), adopt.clone());
    let found_query_rx0 = found_query.clone();
    let dirs_seen_rx = dirs_asked.clone();
    let ensure_rx = ensure_log.clone();
    let recent_loading_rx2 = recent_loading.clone();
    let recent_gen_rx2 = recent_gen.clone();
    let sessions_seen_rx2 = sessions_seen.clone();
    let sub_views_rx2 = sub_views.clone();
    let (host_projects_rx, saved_layout_rx, queues_rx, running_rx, seed_rx, gates_rx) = (host_projects.clone(), saved_layout.clone(), queues.clone(), running.clone(), seed_log.clone(), gates.clone());
    let showing_rx0 = showing.clone();
    let dictation_queues_rx0 = dictation_queues.clone();
    let field_dictation_queues_rx0 = field_dictation_queues.clone();
    use_future(move || {
        let showing_rx = showing_rx0.clone();
        let (host_projects, saved_layout, queues, running, seed_log, gates) = (host_projects_rx.clone(), saved_layout_rx.clone(), queues_rx.clone(), running_rx.clone(), seed_rx.clone(), gates_rx.clone());
        let (events, logs, out, adopt) = (events.clone(), logs_rx.clone(), out_rx.clone(), adopt_rx.clone());
        let found_query_rx = found_query_rx0.clone();
        let dirs_seen = dirs_seen_rx.clone();
        let ensure_log = ensure_rx.clone();
        let recent_loading_rx = recent_loading_rx2.clone();
        let recent_gen_rx = recent_gen_rx2.clone();
        let sessions_seen_rx = sessions_seen_rx2.clone();
        let sub_views_rx = sub_views_rx2.clone();
        let file_links = file_links.clone();
        let dictation_queues_rx = dictation_queues_rx0.clone();
        let field_dictation_queues_rx = field_dictation_queues_rx0.clone();
        async move {
            let Some(mut rx) = events.borrow_mut().take() else { return };
            let mut states: HashMap<SessionId, SessionState> = HashMap::new();
            // Connected again: the next session list says which chats' turns still run.
            let mut resync_turns = false;
            // The session list's revision, and the lists its entries name by key.
            let mut list_rev: u64 = 0;
            let mut shared = chat::wire::SharedLists::default();
            // Coalesce rapid text/thought chunks across paint frames (~33 ms / next rAF) while
            // preserving strict FIFO order before any non-chunk event for the same session.
            let stream_batch = Rc::new(RefCell::new(chat::stream_batch::StreamBatcher::default()));
            let flush_scheduled = Rc::new(std::cell::Cell::new(false));
            let last_flush_ms = Rc::new(std::cell::Cell::new(0.0f64));
            let apply_pending = |chunks: Vec<chat::stream_batch::PendingChunk>| {
                for c in chunks {
                    let log = logs.borrow().get(&c.session_id).copied();
                    if let Some(log) = log {
                        if let Some((child_id, title)) = log.apply_coalesced_chunk(
                            &c.update,
                            c.first_seq,
                            c.last_seq,
                            c.first_at,
                            c.last_at,
                            c.mid,
                        ) {
                            adopt(log, child_id, title, false);
                        }
                    }
                }
            };
            let flush_session_chunks = |sid: &SessionId| {
                let drained = stream_batch.borrow_mut().drain_session(sid);
                if !drained.is_empty() {
                    apply_pending(drained);
                }
            };
            let flush_all_chunks = || {
                let drained = stream_batch.borrow_mut().drain_all();
                if !drained.is_empty() {
                    apply_pending(drained);
                }
            };
            while let Some(ev) = rx.next().await {
                match ev {
                    LinkEvent::Open { address, again } => {
                        flush_all_chunks();
                        link_state.set(LinkState::Open { address });
                        showing_rx.tell(&out, true);
                        if again {
                            // Connected again on its own (the Gateway restarted, or the network blinked):
                            // the host has just sent its lists, layout, queues, running turns and open gates
                            // again. What was asked before is never answered: asked again or let go.
                            let lost: Vec<Waiting> = out.waiting.borrow_mut().drain().map(|(_, w)| w).collect();
                            for w in lost {
                                match w {
                                    Waiting::History(sid, Hist::Newest) => out.history(&sid, Hist::Newest, None, None, PAGE),
                                    Waiting::History(sid, Hist::Older) => {
                                        if let Some(log) = logs.borrow().get(&sid) {
                                            let mut l = log.loading_older;
                                            l.set(false);
                                        }
                                    }
                                    Waiting::Git(tx) | Waiting::Memory(tx) | Waiting::Mail(tx) => {
                                        let _ = tx.send(Err("the connection to the host was lost; ask again".into()));
                                    }
                                    Waiting::Recent(..) => recent_loading_rx.set(None),
                                    _ => {}
                                }
                            }
                            // Running turns and open gates are told again by the host.
                            running.borrow_mut().clear();
                            gates.borrow_mut().clear();
                            tray_gates.set(Vec::new());
                            resync_turns = true;
                            // Each chat shown goes on from where it got to.
                            let shown: Vec<(SessionId, u64)> = logs
                                .borrow()
                                .iter()
                                .filter(|(_, l)| *l.history_asked.peek() && !*l.awaiting_history.peek())
                                .map(|(sid, l)| (sid.clone(), l.next_seq()))
                                .collect();
                            for (sid, from) in shown {
                                out.history(&sid, Hist::CatchUp, None, Some(from), CATCH_UP);
                            }
                        }
                    }
                    LinkEvent::Closed { reason } => {
                        flush_all_chunks();
                        link_state.set(LinkState::Closed { reason });
                        let affected = dictation_queues_rx.borrow_mut().on_link_closed();
                        for sid in affected {
                            if let Some(log) = logs.borrow().get(&sid).copied() {
                                let mut p = log.dictation_pending;
                                p.set(0);
                                let mut e = log.dictation_error;
                                e.set(Some("connection closed while transcribing".into()));
                            }
                        }
                        let field_affected = field_dictation_queues_rx.borrow_mut().on_link_closed();
                        if !field_affected.is_empty() || field_dict_ui.peek().active_target.is_some() {
                            let mut fu = field_dict_ui.write();
                            fu.active_target = None;
                            fu.hold_talking = false;
                            for tid in field_affected {
                                fu.pending_by_target.remove(&tid);
                                fu.error_by_target.insert(tid, "connection closed while transcribing".into());
                            }
                        }
                        let mut w = dictation.write();
                        w.listening = false;
                        w.asking = false;
                    }
                    LinkEvent::BadFrame(e) => dioxus::logger::tracing::warn!("bad frame from host: {e}"),
                    LinkEvent::Message(HostToPage::Registry(r)) => {
                        chat::components::settings::set_host_home(&r.homes);
                        chat::features::display_host::DisplayMountHost::reconcile_flags_global(&r.dev_flags);
                        registry.set(r);
                    }
                    LinkEvent::Message(HostToPage::SafeShare(f)) => chat::safeshare::set_found(&f),
                    // Pioneer's overrides: a chat whose accept-all went on or off gets a line saying so (not at connect).
                    LinkEvent::Message(HostToPage::Permissions(p)) => {
                        if *perms_seen.peek() {
                            for (sid, on) in chat::perms::accept_all_changes(&perms.peek(), &p) {
                                if let Some(log) = logs.borrow().get(&SessionId::new(sid)) {
                                    log.mark(chat::perms::accept_all_line(on));
                                }
                            }
                        }
                        perms.set(p);
                        perms_seen.set(true);
                    }
                    LinkEvent::Message(HostToPage::PioneerAnswered(a)) => {
                        if let Some(list) = gates.borrow_mut().get_mut(&SessionId::new(a.session_id.clone())) {
                            list.retain(|(_, r)| r.tool_call.tool_call_id.0.as_ref() != a.tool_call_id);
                        }
                        tray_gates.write().retain(|g| !(g.session_id.0.as_ref() == a.session_id && g.tool_call_id == a.tool_call_id));
                        if let Some(log) = logs.borrow().get(&SessionId::new(a.session_id.clone())) {
                            log.pioneer(&a.tool_call_id, a.by, a.reason);
                        }
                    }
                    LinkEvent::Message(HostToPage::Workspace(w)) => {
                        chat::safeshare::set_projects(&w.projects);
                        chat::safeshare::set_known(w.safe_share);
                        *host_projects.borrow_mut() = Some(w.projects.clone());
                        *saved_layout.borrow_mut() = Some((w.tabs.clone(), w.active.clone()));
                        workspace.set(Some(w));
                        let next_ep = ws_epoch.peek().wrapping_add(1);
                        ws_epoch.set(next_ep);
                    }
                    // Another page (or this one) changed the shared projects.
                    LinkEvent::Message(HostToPage::Projects(p)) => {
                        chat::safeshare::set_projects(&p.projects);
                        *host_projects.borrow_mut() = Some(p.projects.clone());
                        let mut w = workspace.write();
                        if let Some(w) = w.as_mut() {
                            w.projects = p.projects;
                        }
                    }
                    LinkEvent::Message(HostToPage::Queue(q)) => {
                        if let Some(log) = logs.borrow().get(&SessionId::new(q.session_id.clone())) {
                            log.set_queue(&q.items);
                            log.set_inflight_steers(&q.inflight_steers);
                            log.set_queue_note(q.note.clone());
                        }
                        queues.borrow_mut().insert(q.session_id, (q.items, q.inflight_steers));
                    }
                    LinkEvent::Message(HostToPage::Turn(t)) => {
                        let sid = SessionId::new(t.session_id.clone());
                        flush_session_chunks(&sid);
                        if t.running {
                            running.borrow_mut().insert(t.session_id.clone(), t.held);
                        } else {
                            running.borrow_mut().remove(&t.session_id);
                            gates.borrow_mut().remove(&SessionId::new(t.session_id.clone()));
                            tray_gates.write().retain(|g| g.session_id.0.as_ref() != t.session_id);
                        }
                        if let Some(log) = logs.borrow().get(&SessionId::new(t.session_id.clone())) {
                            if t.running {
                                log.turn_running();
                                log.set_held(t.held);
                            } else {
                                log.turn_note_ended(t.stop_reason, t.error);
                            }
                        }
                    }
                    LinkEvent::Message(HostToPage::Answered(a)) => {
                        let sid = SessionId::new(a.session_id.clone());
                        flush_session_chunks(&sid);
                        if let Some(list) = gates.borrow_mut().get_mut(&sid) {
                            list.retain(|(_, r)| r.tool_call.tool_call_id.0.as_ref() != a.tool_call_id);
                        }
                        tray_gates.write().retain(|g| !(g.session_id.0.as_ref() == a.session_id && g.tool_call_id == a.tool_call_id));
                        if let Some(log) = logs.borrow().get(&sid) {
                            log.answered(&a.tool_call_id, &a.option_id);
                        }
                    }
                    LinkEvent::Message(HostToPage::Folders(f)) => folders.set(f),
                    LinkEvent::Message(HostToPage::Pending(p)) => pending.set(p.items),
                    LinkEvent::Message(HostToPage::MemoryChanged(c)) => chat::components::dt_viewer::changed(c.session),
                    LinkEvent::Message(HostToPage::RosterChanged) => chat::features::roll::notify_roster_changed(),
                    LinkEvent::Message(HostToPage::Services(m)) => {
                        if *services_state.peek() != m {
                            services_state.set(m);
                        }
                    }
                    LinkEvent::Message(HostToPage::MailState(m)) => {
                        if *mail_state.peek() != m {
                            mail_state.set(m);
                        }
                    }
                    LinkEvent::Message(HostToPage::Settings(mut s)) => {
                        if *keep_folds.peek() != s.settings.folding.remember {
                            keep_folds.set(s.settings.folding.remember);
                        }
                        // A refused change stays said until this page's next change.
                        s.refused = settings.peek().refused.clone();
                        chat::safeshare::set_settings(&s.settings.safe_share);
                        let mut live_flags = registry.peek().dev_flags.clone();
                        for (k, v) in &s.settings.prototype {
                            live_flags.set_prototype(k, *v);
                        }
                        chat::features::display_host::DisplayMountHost::reconcile_flags_global(&live_flags);
                        settings.set(s);
                    }
                    LinkEvent::Message(m @ (HostToPage::Sessions(_) | HostToPage::SessionsChanged(_))) => {
                        let shown = (*open.peek()).map(|l| l.entry.peek().session_id.clone());
                        let hidden = web_sys::window().and_then(|w| w.document()).map(|d| d.hidden()).unwrap_or(false);
                        // The whole list on connect; afterwards only what changed (remote lag, item 65): each entry
                        // whole again here, its commands and options looked up by key, so everything below sees
                        // the same entries as before.
                        let (changed, full): (Vec<SessionEntry>, Option<Sessions>) = match m {
                            HostToPage::Sessions(f) => {
                                sessions_seen_rx.set(true);
                                list_rev = f.rev;
                                shared = f.lists;
                                let mut list = f.sessions;
                                for e in list.iter_mut() {
                                    e.hydrate(&shared);
                                }
                                (list.clone(), Some(Sessions { sessions: list }))
                            }
                            HostToPage::SessionsChanged(ch) => {
                                // Already in the whole list this connection got.
                                if ch.rev <= list_rev {
                                    continue;
                                }
                                list_rev = ch.rev;
                                let ids: Vec<SessionId> = ch.changed.iter().map(|c| c.entry.session_id.clone()).collect();
                                let mut w = sessions.write();
                                chat::wire::apply_changed(&mut w.sessions, &mut shared, ch);
                                (w.sessions.iter().filter(|e| ids.contains(&e.session_id)).cloned().collect(), None)
                            }
                            _ => unreachable!(),
                        };
                        for e in &changed {
                            // A notification when a session starts waiting on the person, or finishes,
                            // unless it is the one in view.
                            let before = states.insert(e.session_id.clone(), e.state);
                            let in_view = !hidden && shown.as_ref() == Some(&e.session_id);
                            if !in_view && before.is_some() && before != Some(e.state) {
                                let name = e.title.clone().unwrap_or_else(|| "a session".into());
                                // Each kind can be switched off in Settings › Notifications.
                                let sw = settings.peek().settings.switches.clone();
                                let said = match (before, e.state) {
                                    (_, SessionState::WaitingOnYou) if sw.notify_waiting => Some(format!("{} is waiting on you", e.agent.0.rsplit('/').next().unwrap_or(""))),
                                    (Some(SessionState::Working), SessionState::Idle) if sw.notify_finished => Some(format!("{} finished", e.agent.0.rsplit('/').next().unwrap_or(""))),
                                    _ => None,
                                };
                                // Safe-Share: while any window is on, a notice is masked, and none about a
                                // private project's chat is sent (a desktop notice belongs to no window).
                                if let Some((t, b)) = said.and_then(|t| chat::safeshare::notice(&t, &name, e.session_id.0.as_ref(), &e.folder.path)) {
                                    notify(&t, &b);
                                }
                            }
                            // Keep each log's header in step with the host's list.
                            if let Some(log) = logs.borrow().get(&e.session_id) {
                                // Connected again: a turn the host no longer runs is over.
                                if resync_turns && !matches!(e.state, SessionState::Working | SessionState::WaitingOnYou | SessionState::Starting) {
                                    log.turn_gone();
                                }
                                let mut entry = log.entry;
                                // Rewound, here or in another window: its rows from that message on go.
                                if e.branches.len() > entry.peek().branches.len() {
                                    flush_session_chunks(&e.session_id);
                                    if let Some(b) = e.branches.last() {
                                        log.truncate_from(b.seq);
                                    }
                                }
                                if *entry.peek() != *e {
                                    entry.set(e.clone());
                                }
                                let mut options = log.options;
                                if e.config_options.is_some() && *options.peek() != e.config_options {
                                    options.set(e.config_options.clone());
                                }
                                let mut modes = log.modes;
                                if e.modes.is_some() && modes.peek().is_none() {
                                    modes.set(e.modes.clone());
                                }
                            }
                        }
                        if let Some(s) = full {
                            resync_turns = false;
                            sessions.set(s);
                        }
                    }
                    LinkEvent::Message(HostToPage::SessionUpdate(n)) => {
                        // A finished tool call may have made a file a link can now point at,
                        // and any Completed/Failed tool call cannot still hold an open approval gate.
                        if let chat::wire::acp::v1::SessionUpdate::ToolCallUpdate(u) = &n.update {
                            if u.fields.status == Some(chat::wire::acp::v1::ToolCallStatus::Completed) {
                                file_links.forget_missing(&n.session_id.0);
                            }
                            if matches!(
                                u.fields.status,
                                Some(
                                    chat::wire::acp::v1::ToolCallStatus::Completed
                                        | chat::wire::acp::v1::ToolCallStatus::Failed
                                )
                            ) {
                                let tcid = u.tool_call_id.0.as_ref();
                                if let Some(list) = gates.borrow_mut().get_mut(&n.session_id) {
                                    list.retain(|(_, r)| r.tool_call.tool_call_id.0.as_ref() != tcid);
                                }
                                tray_gates
                                    .write()
                                    .retain(|g| !(g.session_id == n.session_id && g.tool_call_id == tcid));
                            }
                        }
                        let seq = seq_of(&n);
                        let at = Some(chat::wire::at_of(&n).unwrap_or_else(chat::model::now_ms));
                        let mid = chat::wire::mid_turn_of(&n);
                        let log = logs.borrow().get(&n.session_id).copied();
                        if let Some(log) = log {
                            let is_newer_seq = seq.is_none_or(|s| log.newest_recorded_seq().is_none_or(|n| s > n));
                            if chat::stream_batch::StreamBatcher::is_coalescable(&n.update)
                                && !*log.awaiting_history.peek()
                                && is_newer_seq
                            {
                                stream_batch.borrow_mut().push(n.session_id, n.update, seq, at, mid);
                                if !flush_scheduled.replace(true) {
                                    let sb = stream_batch.clone();
                                    let sched = flush_scheduled.clone();
                                    let last_ms = last_flush_ms.clone();
                                    let logs_f = logs.clone();
                                    let adopt_f = adopt.clone();
                                    spawn(async move {
                                        const FRAME_MIN_MS: f64 = 33.0;
                                        let elapsed = js_sys::Date::now() - last_ms.get();
                                        if elapsed < FRAME_MIN_MS {
                                            let wait = (FRAME_MIN_MS - elapsed).ceil() as i32;
                                            if wait > 0 {
                                                chat::clock::sleep_ms(wait).await;
                                            }
                                        }
                                        chat::clock::next_frame_or_ms(50).await;
                                        sched.set(false);
                                        last_ms.set(js_sys::Date::now());
                                        let drained = sb.borrow_mut().drain_all();
                                        for c in drained {
                                            let log = logs_f.borrow().get(&c.session_id).copied();
                                            if let Some(log) = log {
                                                if let Some((child_id, title)) = log.apply_coalesced_chunk(
                                                    &c.update,
                                                    c.first_seq,
                                                    c.last_seq,
                                                    c.first_at,
                                                    c.last_at,
                                                    c.mid,
                                                ) {
                                                    adopt_f(log, child_id, title, false);
                                                }
                                            }
                                        }
                                    });
                                }
                            } else {
                                flush_session_chunks(&n.session_id);
                                if let Some((child_id, title)) = log.apply_seq_mid(&n.update, seq, at, mid) {
                                    adopt(log, child_id, title, false);
                                }
                            }
                        }
                    }
                    LinkEvent::Message(HostToPage::RequestPermission { id, request }) => {
                        flush_session_chunks(&request.session_id);
                        let list = &mut *gates.borrow_mut();
                        let list = list.entry(request.session_id.clone()).or_default();
                        if !list.iter().any(|(i, _)| *i == id) {
                            list.push((id.clone(), request.clone()));
                        }
                        {
                            let mut tg = tray_gates.write();
                            let tcid = request.tool_call.tool_call_id.0.to_string();
                            if !tg.iter().any(|g| g.request_id == id || (g.session_id == request.session_id && g.tool_call_id == tcid)) {
                                let requested_at_ms = chat::wire::perms::requested_at_ms(request.meta.as_ref())
                                    .unwrap_or_else(|| chat::model::now_ms().max(0.0) as u64);
                                tg.push(chat::components::TrayGate {
                                    request_id: id.clone(),
                                    session_id: request.session_id.clone(),
                                    tool_call_id: tcid,
                                    request: request.clone(),
                                    requested_at_ms,
                                });
                            }
                        }
                        if let Some(log) = logs.borrow().get(&request.session_id) {
                            // Before its history is in, the gate waits (it would land ahead of it).
                            if !*log.awaiting_history.peek() {
                                log.held(&request, id);
                            }
                        }
                    }
                    LinkEvent::Message(HostToPage::AutoAnswered(a)) => {
                        flush_session_chunks(&a.session_id);
                        if let Some(list) = gates.borrow_mut().get_mut(&a.session_id) {
                            list.retain(|(_, r)| r.tool_call.tool_call_id.0.as_ref() != a.tool_call_id);
                        }
                        tray_gates.write().retain(|g| !(g.session_id == a.session_id && g.tool_call_id == a.tool_call_id));
                        if let Some(log) = logs.borrow().get(&a.session_id) {
                            log.kept(&a.tool_call_id, a.rule);
                        }
                    }
                    LinkEvent::Message(HostToPage::Dictation(d)) => {
                        let outcome = dictation_queues_rx.borrow_mut().on_host_frame(
                            d.id,
                            d.text.clone(),
                            d.done,
                            d.error.clone(),
                        );
                        if let Some(sid) = outcome.session_id {
                            if outcome.is_live_interim {
                                let mut w = dictation.write();
                                if d.id == w.generation && w.listening {
                                    w.text = d.text;
                                }
                            }
                            if let Some(log) = logs.borrow().get(&sid).copied() {
                                apply_dictation_drain(
                                    log,
                                    outcome.drained,
                                    dictation_queues_rx.borrow().pending_for(&sid),
                                );
                            }
                        } else {
                            let fout = field_dictation_queues_rx.borrow_mut().on_host_frame(
                                d.id,
                                d.text.clone(),
                                d.done,
                                d.error.clone(),
                            );
                            if let Some(tid) = fout.target_id {
                                if fout.is_live_interim {
                                    if let Some(anc) = fout.live_anchor.as_ref() {
                                        chat::field_dictation::apply_field_interim(tid, anc, &d.text);
                                    }
                                    let mut w = dictation.write();
                                    if d.id == w.generation && w.listening {
                                        w.text = d.text;
                                    }
                                }
                                let pending = field_dictation_queues_rx.borrow().pending_for(tid);
                                chat::field_dictation::apply_field_drain(tid, fout.drained, pending, field_dict_ui);
                            }
                        }
                        if d.error.is_some() {
                            let mut w = dictation.write();
                            if d.id == w.generation {
                                w.listening = false;
                            }
                            let mut fu = field_dict_ui.write();
                            if fu.active_generation == d.id {
                                fu.active_target = None;
                                fu.hold_talking = false;
                            }
                        }
                    }
                    LinkEvent::Message(HostToPage::Response { id, outcome }) => {
                        let w = out.waiting.borrow_mut().remove(&id);
                        let Some(w) = w else { continue };
                        match (w, outcome) {
                            (Waiting::Start, Ok(v)) => match serde_json::from_value::<SessionEntry>(v) {
                                Ok(entry) => {
                                    let log = SessionLog::new(entry.clone()).with_keep(keep_folds);
                                    seed_log(log);
                                    let mut asked = log.history_asked;
                                    asked.set(true);
                                    logs.borrow_mut().insert(entry.session_id.clone(), log);
                                    log_index.write().insert(entry.session_id, log);
                                    subagent.set(None);
                                    open.set(Some(log));
                                    *open_tick.write() += 1;
                                    notice.set(None);
                                }
                                Err(e) => dioxus::logger::tracing::warn!("bad session entry: {e}"),
                            },
                            (Waiting::Start, Err(e)) => notice.set(Some(format!("Could not start: {}", e.message))),
                            (Waiting::Prompt(sid), outcome) => {
                                // The turn's end reaches every page as `host/turn` (and the host sends
                                // the next queued message); here only what never reached the agent.
                                let Some(log) = logs.borrow().get(&sid).copied() else { continue };
                                match outcome.map(serde_json::from_value::<PromptResponse>) {
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => log.turn_note_ended(None, Some(format!("unreadable turn end: {e}"))),
                                    Err(e) => log.turn_note_ended(None, Some(e.message)),
                                }
                            }
                            (Waiting::History(sid, hist), Ok(v)) => {
                                flush_session_chunks(&sid);
                                let Ok(page) = serde_json::from_value::<HistoryPage>(v) else { continue };
                                let Some(log) = logs.borrow().get(&sid).copied() else { continue };
                                let children = match hist {
                                    Hist::Newest => {
                                        if page.events.is_empty() && sub_views_rx.borrow().contains(&sid) {
                                            let mut ro = log.read_only;
                                            ro.set(Some("No record of this sub-agent on this machine: neither this host nor its agent kept its steps.".into()));
                                        }
                                        if let Some(about) = page.subagent.clone() {
                                            if let Some(t) = about.title.clone().filter(|t| !t.is_empty()) {
                                                let mut e = log.entry;
                                                e.write().title = Some(t);
                                            }
                                            let mut a = log.about;
                                            a.set(Some(about));
                                        }
                                        let c = log.load_events(&page.events, page.has_more);
                                        // Gates still open on the host, now that the cards are in.
                                        if let Some(list) = gates.borrow().get(&sid) {
                                            for (id, r) in list {
                                                log.held(r, id.clone());
                                            }
                                        }
                                        c
                                    }
                                    Hist::Older => {
                                        let c = log.prepend_events(&page.events, page.has_more);
                                        let mut l = log.loading_older;
                                        l.set(false);
                                        c
                                    }
                                    Hist::Rehydrate(row) => {
                                        log.rehydrate(row, &page.events);
                                        vec![]
                                    }
                                    Hist::CatchUp => {
                                        let c = log.catch_up(&page.events);
                                        // A longer gap: on from where it got to.
                                        if page.events.len() as u32 >= CATCH_UP {
                                            let from = log.next_seq();
                                            out.history(&sid, Hist::CatchUp, None, Some(from), CATCH_UP);
                                        }
                                        // Gates the host told again, now that the cards are in.
                                        if let Some(list) = gates.borrow().get(&sid) {
                                            for (id, r) in list {
                                                log.held(r, id.clone());
                                            }
                                        }
                                        c
                                    }
                                };
                                for (child, title) in children {
                                    adopt(log, child, title, true);
                                }
                            }
                            (Waiting::Dirs(n), Ok(v)) => {
                                if n == dirs_seen.get() {
                                    if let Ok(l) = serde_json::from_value::<chat::wire::DirListing>(v) {
                                        dirs.set(Some(l));
                                    }
                                }
                            }
                            (Waiting::CreateDir(n), Ok(v)) => {
                                dirs_create_busy.set(false);
                                dirs_create_err.set(None);
                                if n == dirs_seen.get() {
                                    if let Ok(l) = serde_json::from_value::<chat::wire::DirListing>(v) {
                                        dirs.set(Some(l));
                                        *dirs_create_ok.write() += 1;
                                    }
                                }
                            }
                            (Waiting::CreateDir(_), Err(e)) => {
                                dirs_create_busy.set(false);
                                let why = e.data.as_ref().and_then(|d| d.as_str().map(str::to_owned)).unwrap_or(e.message);
                                dirs_create_err.set(Some(why));
                            }
                            (Waiting::Resume(sid), Ok(_)) => {
                                // Started: the chat opens with its history, live.
                                let entry = sessions.peek().sessions.iter().find(|e| e.session_id == sid).cloned();
                                // The borrow ends before `ensure_log` takes its own (both in one expression
                                // panicked: "RefCell already borrowed", and the page stopped until a reload).
                                let known = logs.borrow().get(&sid).copied();
                                let log = known.or_else(|| entry.map(|e| ensure_log(&e)));
                                if let Some(log) = log {
                                    subagent.set(None);
                                    open.set(Some(log));
                                    *open_tick.write() += 1;
                                    notice.set(None);
                                }
                            }
                            (Waiting::Recent(_, g), Ok(_)) if g != recent_gen_rx.get() => {}
                            (Waiting::Recent(offset, _), Ok(v)) => {
                                recent_loading_rx.set(None);
                                if let Ok(page) = serde_json::from_value::<chat::wire::RecentPage>(v) {
                                    if offset == 0 {
                                        recent.set(Some(page));
                                    } else {
                                        let mut w = recent.write();
                                        match w.as_mut() {
                                            Some(cur) if cur.rows.len() as u32 == offset => {
                                                cur.rows.extend(page.rows);
                                                cur.has_more = page.has_more;
                                                cur.total = page.total;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            (Waiting::Recent(..), Err(_)) => recent_loading_rx.set(None),
                            (Waiting::Import, Ok(v)) => {
                                if let Ok(entry) = serde_json::from_value::<SessionEntry>(v) {
                                    let sid = entry.session_id.clone();
                                    let known = logs.borrow().get(&sid).copied();
                                    let log = known.unwrap_or_else(|| ensure_log(&entry));
                                    subagent.set(None);
                                    open.set(Some(log));
                                    *open_tick.write() += 1;
                                    notice.set(None);
                                }
                            }
                            // The list shows it from `host/sessions`; nothing opens or starts.
                            (Waiting::BringIn, Ok(_)) => {}
                            (Waiting::BringIn, Err(e)) => {
                                let why = e.data.as_ref().and_then(|d| d.as_str()).map(str::to_owned).unwrap_or(e.message);
                                notice.set(Some(format!("Could not bring it in: {why}")));
                            }
                            (Waiting::Import, Err(e)) => {
                                let why = e.data.as_ref().and_then(|d| d.as_str()).map(str::to_owned).unwrap_or(e.message);
                                notice.set(Some(format!("Could not start it here: {why}")));
                            }
                            (Waiting::ReadOnly(row), Ok(v)) => {
                                if let Ok(page) = serde_json::from_value::<HistoryPage>(v) {
                                    let log = read_only_log(&row, &page.events);
                                    log_index.write().insert(log.entry.peek().session_id.clone(), log);
                                    subagent.set(None);
                                    open.set(Some(log));
                                    *open_tick.write() += 1;
                                    notice.set(None);
                                }
                            }
                            (Waiting::ReadOnly(_), Err(e)) => notice.set(Some(format!("Could not read it: {}", e.message))),
                            (Waiting::ReadOnlyRestore(sid), Ok(v)) => {
                                let page = serde_json::from_value::<HistoryPage>(v).ok();
                                let log = match page.as_ref().and_then(|p| p.row.clone().map(|r| (r, p))) {
                                    Some((row, page)) => read_only_log(&row, &page.events),
                                    None => stub_log(&sid, "it could not be read again from this machine's records".into()),
                                };
                                log_index.write().insert(sid, log);
                            }
                            (Waiting::Found(q), Ok(v)) => {
                                if *found_query_rx.borrow() == q {
                                    if let Ok(page) = serde_json::from_value::<chat::wire::RecentPage>(v) {
                                        found.set(Some(page));
                                    }
                                }
                            }
                            (Waiting::FolderRows, Ok(v)) => {
                                if let Ok(page) = serde_json::from_value::<chat::wire::RecentPage>(v) {
                                    if folder_rows.peek().as_ref() != Some(&page) {
                                        folder_rows.set(Some(page));
                                    }
                                }
                            }
                            (Waiting::Settings, Err(e)) => settings.write().refused = Some(e.message),
                            (Waiting::SetConfigOption(sid), Ok(_)) => {
                                if let Some(log) = logs.borrow().get(&sid).copied() {
                                    let mut ce = log.config_error;
                                    ce.set(None);
                                }
                            }
                            (Waiting::SetConfigOption(sid), Err(e)) => {
                                let why = e
                                    .data
                                    .as_ref()
                                    .and_then(|d| d.as_str().map(str::to_owned))
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(e.message);
                                if let Some(log) = logs.borrow().get(&sid).copied() {
                                    let mut ce = log.config_error;
                                    ce.set(Some(why));
                                } else {
                                    notice.set(Some(why));
                                }
                            }
                            (Waiting::Git(tx) | Waiting::Memory(tx), outcome) => {
                                let _ = tx.send(outcome.map_err(|e| e.data.as_ref().and_then(|d| d.as_str().map(str::to_owned)).unwrap_or(e.message)));
                            }
                            (Waiting::Mail(tx), outcome) => {
                                let _ = tx.send(outcome.map_err(|e| e.data.as_ref().and_then(|d| d.as_str().map(str::to_owned)).unwrap_or(e.message)));
                            }
                            (Waiting::ReadOnlyRestore(sid), Err(e)) => {
                                let why = format!("it could not be read again: {}", e.message);
                                log_index.write().insert(sid.clone(), stub_log(&sid, why));
                            }
                            (Waiting::Resume(_), Err(e)) => notice.set(Some(format!("Could not start: {}", e.message))),
                            // Rewound: the rows from that message on go, then the message is sent.
                            (Waiting::Rewind(sid, seq, text, blocks), Ok(_)) => {
                                flush_session_chunks(&sid);
                                notice.set(None);
                                if let Some(log) = logs.borrow().get(&sid).copied() {
                                    log.truncate_from(seq);
                                    let mut r = log.rewind;
                                    r.set(None);
                                    out.prompt(log, text, blocks);
                                }
                            }
                            // Not rewound: everything as it was, the message back in the box.
                            (Waiting::Rewind(sid, _, text, _), Err(e)) => {
                                let why = e.data.as_ref().and_then(|d| d.as_str()).map(str::to_owned).unwrap_or(e.message);
                                notice.set(Some(format!("Could not rewind: {why}")));
                                if let Some(log) = logs.borrow().get(&sid).copied() {
                                    log.edit_draft(|d| d.text = text);
                                }
                            }
                            (Waiting::Fork(orig), Ok(v)) => {
                                // The fork opens in a new pane beside the original's, with its history
                                // (the original's, copied); the original's pane keeps what it shows.
                                if let Ok(entry) = serde_json::from_value::<SessionEntry>(v) {
                                    let known = logs.borrow().get(&entry.session_id).copied();
                                    let log = known.unwrap_or_else(|| ensure_log(&entry));
                                    subagent.set(None);
                                    open_beside.set(Some(orig));
                                    open.set(Some(log));
                                    *open_tick.write() += 1;
                                }
                                notice.set(None);
                            }
                            (Waiting::Fork(_), Err(e)) => {
                                let why = e.data.as_ref().and_then(|d| d.as_str()).map(str::to_owned).unwrap_or(e.message);
                                notice.set(Some(format!("Could not fork it: {why}")));
                            }
                            (Waiting::Resolve(session), Ok(v)) => {
                                if let Ok(r) = serde_json::from_value::<ResolvedPaths>(v) {
                                    let mut cache = path_cache.write();
                                    for p in r.results {
                                        let answer = match (p.rel, p.abs) {
                                            (Some(rel), Some(abs)) => Resolved::File { rel, abs },
                                            _ => Resolved::Missing,
                                        };
                                        cache.insert((session.clone(), p.raw), answer);
                                    }
                                }
                            }
                            (Waiting::Review, Ok(v)) => {
                                if let Ok(r) = serde_json::from_value::<Review>(v) {
                                    review.set(Some(r));
                                }
                            }
                            (Waiting::History(sid, Hist::Newest), Err(_)) => {
                                // No page: what arrived live is shown as it is.
                                if let Some(log) = logs.borrow().get(&sid).copied() {
                                    log.load_events(&[], false);
                                }
                            }
                            (Waiting::History(sid, Hist::Older), Err(_)) => {
                                if let Some(log) = logs.borrow().get(&sid) {
                                    let mut l = log.loading_older;
                                    l.set(false);
                                }
                            }
                            (_, Err(e)) => dioxus::logger::tracing::warn!("host: {}", e.message),
                            _ => {}
                        }
                    }
                }
            }
        }
    });

    // The window hidden or shown again: it shows no chats while hidden.
    {
        let (out, showing) = (out.clone(), showing.clone());
        use_hook(move || {
            use wasm_bindgen::{JsCast, closure::Closure};
            let on_vis = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| showing.tell(&out, false));
            if let Some(d) = web_sys::window().and_then(|w| w.document()) {
                let _ = d.add_event_listener_with_callback("visibilitychange", on_vis.as_ref().unchecked_ref());
            }
            on_vis.forget();
        });
    }

    let on_intent = move |intent: ChatIntent| {
        // The browser asks once whether this page may notify, on the person's first action.
        if !asked_notifications.get() {
            asked_notifications.set(true);
            let _ = web_sys::Notification::request_permission();
        }
        let log_of = |sid: &SessionId| logs.borrow().get(sid).copied();
        // Sending into an archived chat brings it back first.
        let restore_if_archived = |sid: &SessionId| {
            if sessions.peek().sessions.iter().any(|e| &e.session_id == sid && e.archived_at.is_some()) {
                let s = sid.0.to_string();
                out.request(Waiting::Other, |id| PageToHost::Archive { id, session_id: s, archived: false });
            }
        };
        // What a message carries besides its words (kept while a chat is rewound first).
        let intent_blocks = match &intent {
            ChatIntent::PromptWith { blocks, .. } => Some(blocks.clone()),
            _ => None,
        };
        let intent_kind = match &intent {
            ChatIntent::ArchiveChat { .. } => 1,
            _ => 0,
        };
        match intent {
            // A rewind being made: the chat is rewound first, then the message goes.
            ChatIntent::Prompt { session_id, text } | ChatIntent::PromptWith { session_id, text, .. }
                if log_of(&session_id).is_some_and(|l| l.rewind.peek().is_some()) =>
            {
                let blocks = match &intent_blocks { Some(b) => b.clone(), None => vec![] };
                let seq = log_of(&session_id).and_then(|l| l.rewind.peek().as_ref().map(|r| r.seq)).unwrap_or(0);
                let name = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).map(|e| e.shown_name()).unwrap_or_default();
                notice.set(Some(format!("Rewinding {name}…")));
                let s = session_id.0.to_string();
                out.request(Waiting::Rewind(session_id.clone(), seq, text, blocks), |id| PageToHost::Rewind { id, session_id: s, seq });
            }
            ChatIntent::Prompt { session_id, text } => {
                dictation_queues.borrow_mut().on_session_sent(&session_id);
                restore_if_archived(&session_id);
                if let Some(log) = log_of(&session_id) {
                    out.prompt(log, text, vec![]);
                }
            }
            ChatIntent::PromptWith { session_id, text, blocks } => {
                dictation_queues.borrow_mut().on_session_sent(&session_id);
                restore_if_archived(&session_id);
                if let Some(log) = log_of(&session_id) {
                    out.prompt(log, text, blocks);
                }
            }
            // Rewind to here: what came before shows, the message goes in the box; nothing is sent.
            ChatIntent::RewindTo { session_id, seq, text } => {
                if let Some(log) = log_of(&session_id) {
                    if !matches!(*log.turn.peek(), chat::model::TurnState::Running | chat::model::TurnState::Stopping) {
                        let was = log.rewind.peek().as_ref().map(|r| r.draft.clone()).unwrap_or_else(|| log.draft.peek().clone());
                        let mut r = log.rewind;
                        r.set(Some(chat::model::Rewinding { seq, draft: was }));
                        log.edit_draft(|d| *d = chat::drafts::Draft { text, ..Default::default() });
                    }
                }
            }
            ChatIntent::RewindCancel { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    let mut r = log.rewind;
                    let was = r.peek().as_ref().map(|x| x.draft.clone());
                    r.set(None);
                    if let Some(d) = was {
                        log.edit_draft(|x| *x = d);
                    }
                }
            }
            // The queue is the host's: every page shows the same chips, and the host sends them.
            ChatIntent::Queue { session_id, text, blocks } => {
                dictation_queues.borrow_mut().on_session_sent(&session_id);
                out.send(&PageToHost::QueueOp { session_id: session_id.0.to_string(), op: chat::wire::QueueOp::Add { text, blocks } });
            }
            ChatIntent::TellNow { session_id } => {
                out.send(&PageToHost::QueueOp { session_id: session_id.0.to_string(), op: chat::wire::QueueOp::TellNow });
            }
            ChatIntent::Unqueue { session_id, index } => {
                if let Some(id) = log_of(&session_id).and_then(|l| l.queued_id(index)) {
                    out.send(&PageToHost::QueueOp { session_id: session_id.0.to_string(), op: chat::wire::QueueOp::Drop { id } });
                }
            }
            ChatIntent::SendNow { session_id, index } => {
                // The chosen message goes first; the host stops the running turn and sends it when
                // the turn has ended (a steer never lands inside a running turn).
                if let Some(log) = log_of(&session_id) {
                    if let Some(id) = log.queued_id(index) {
                        log.stopping();
                        out.send(&PageToHost::QueueOp { session_id: session_id.0.to_string(), op: chat::wire::QueueOp::SendNow { id } });
                    }
                }
            }
            ChatIntent::InterruptAndSend { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    log.stopping();
                }
                out.send(&PageToHost::QueueOp { session_id: session_id.0.to_string(), op: chat::wire::QueueOp::InterruptAndSend });
            }
            ChatIntent::Cancel { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    log.stopping();
                }
                out.send(&PageToHost::Cancel(CancelNotification::new(session_id)))
            }
            ChatIntent::NewSession { folder, agent, project } => {
                let name = folder.rsplit('/').next().unwrap_or(&folder).to_owned();
                let label = agent.0.rsplit('/').next().unwrap_or(&agent.0).to_owned();
                open.set(None);
                subagent.set(None);
                notice.set(Some(format!("Starting {label} in {name}…")));
                out.request(Waiting::Start, |id| PageToHost::StartSession { id, request: StartSession { folder, agent, project } });
            }
            ChatIntent::ShutdownChat { session_id, .. } | ChatIntent::ArchiveChat { session_id, .. } => {
                let archive = matches!(intent_kind, 1);
                // Archived, the chat leaves the screen. Shut down, it stays where it is shown.
                let shown = (*open.peek()).map(|l| l.entry.peek().session_id.clone());
                if archive && shown.as_ref() == Some(&session_id) {
                    subagent.set(None);
                    open.set(None);
                }
                if let Some(log) = log_of(&session_id) {
                    if matches!(*log.turn.peek(), chat::model::TurnState::Running) {
                        log.stopping();
                    }
                }
                let sid = session_id.0.to_string();
                if archive {
                    out.request(Waiting::Other, |id| PageToHost::Archive { id, session_id: sid, archived: true });
                } else {
                    out.request(Waiting::Other, |id| PageToHost::Shutdown { id, session_id: sid });
                }
            }
            ChatIntent::RestoreChat { session_id } => {
                let sid = session_id.0.to_string();
                out.request(Waiting::Other, |id| PageToHost::Archive { id, session_id: sid, archived: false });
            }
            ChatIntent::KeepRunning { session_id, on } => {
                let sid = session_id.0.to_string();
                out.request(Waiting::Other, |id| PageToHost::KeepRunning { id, session_id: sid, on });
            }
            ChatIntent::RenameChat { session_id, name } => {
                let sid = session_id.0.to_string();
                out.request(Waiting::Other, |id| PageToHost::Rename { id, session_id: sid, name });
            }
            ChatIntent::EnsureLog { session_id } => {
                // A pane restored after a reload: its chat's log, a read-only conversation read again,
                // or (once the host's list is in) a plain note that the chat is not here.
                if log_index.peek().contains_key(&session_id) {
                    return;
                }
                // A sub-agent in a pane of its own: its log (the one its parent's card streams into, or
                // a new one with its record from the host), read-only; nothing is started.
                let parent = sessions.peek().sessions.iter().find_map(|e| e.subagents.iter().find(|c| c.is(session_id.0.as_ref())).map(|c| (e.clone(), c.title.clone(), c.state == "running")));
                if let Some((p, title, running)) = parent {
                    // Its parent's log too: its card holds the task, and adopts this same log.
                    ensure_log(&p);
                    let why = format!("A sub-agent of “{}”: its own record, read-only", p.shown_name());
                    let log = match log_of(&session_id) {
                        Some(l) => l,
                        None => {
                            let mut entry = p.clone();
                            entry.session_id = session_id.clone();
                            entry.title = Some(title);
                            entry.name = None;
                            entry.modes = None;
                            entry.config_options = None;
                            entry.subagents = vec![];
                            entry.commands = vec![];
                            entry.usage = None;
                            let l = SessionLog::new(entry).with_keep(keep_folds);
                            logs.borrow_mut().insert(session_id.clone(), l);
                            sub_views.borrow_mut().insert(session_id.clone());
                            let mut asked = l.history_asked;
                            asked.set(true);
                            let mut aw = l.awaiting_history;
                            aw.set(true);
                            out.history(&session_id, Hist::Newest, None, None, PAGE);
                            l
                        }
                    };
                    let mut ro = log.read_only;
                    ro.set(Some(why));
                    // Its own name and state on the pane's status line, not its parent's.
                    let mut en = log.entry;
                    en.with_mut(|x| {
                        x.agent = chat::wire::AgentId(x.title.clone().unwrap_or_else(|| "sub-agent".into()));
                        x.state = if running { SessionState::Working } else { SessionState::Done };
                    });
                    log_index.write().insert(session_id, log);
                    return;
                }
                if log_of(&session_id).is_some() {
                    return;
                }
                let entry = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).cloned();
                if let Some(e) = entry {
                    ensure_log(&e);
                    return;
                }
                if !sessions_seen.get() || !restoring.borrow_mut().insert(session_id.clone()) {
                    return;
                }
                let id = session_id.0.to_string();
                // A read-only source: an agent's whose conversations can't be brought in (its entry,
                // or one that is not an agent (Zed's own agent; its entry, B10).
                let read_only_src = |src: &str| chat::agents::read_only_source_untracked(src).is_some() || src == "branch" || registry.peek().agents.iter().filter_map(|a| a.sessions.as_ref()).any(|x| x.source == src && !x.bring_in);
                match id.split_once(':').filter(|(src, _)| read_only_src(src)) {
                    Some((source, rest)) => {
                        let (source, rest) = (source.to_owned(), rest.to_owned());
                        out.request(Waiting::ReadOnlyRestore(session_id.clone()), |id| PageToHost::ReadOnly { id, source, session_id: rest });
                    }
                    None => {
                        let why = "this chat is not in this host's list (it may have been removed, or it belongs to another host's data); close the pane or open another chat".to_owned();
                        log_index.write().insert(session_id.clone(), stub_log(&session_id, why));
                    }
                }
            }
            ChatIntent::SaveWorkspace(w) => {
                // Projects are shared: what changed goes as operations, applied once by the host.
                let known = host_projects.borrow().clone();
                if let Some(known) = known {
                    for op in chat::workspace::project_ops(&known, &w.projects) {
                        out.send(&PageToHost::Project(op));
                    }
                }
                // What this window shows now: every pane's chat in its open visible tab.
                let tab = chat::components::shown_active(
                    &w,
                    chat::safeshare::project_absent_now,
                )
                .map(|i| &w.tabs[i]);
                *showing.panes.borrow_mut() = tab.map(|t| chat::workspace::panes(&t).into_iter().filter_map(|(_, s)| s).collect()).unwrap_or_default();
                showing.tell(&out, false);
                // Tabs and layouts are this window's own.
                let layout = (w.tabs, w.active);
                let should_save = match saved_layout.borrow().as_ref() {
                    None => true,
                    Some(prev) => {
                        let prev_snap = chat::features::display_host::LayoutSnapshot {
                            active: prev.1.clone(),
                            tabs: prev.0.clone(),
                        };
                        let next_snap = chat::features::display_host::LayoutSnapshot {
                            active: layout.1.clone(),
                            tabs: layout.0.clone(),
                        };
                        chat::features::display_host::DisplayMountHost::should_persist_layout_global(
                            &prev_snap,
                            &next_snap,
                        )
                    }
                };
                if should_save {
                    *saved_layout.borrow_mut() = Some(layout.clone());
                    out.send(&PageToHost::SaveLayout(chat::wire::WindowLayout { window: window_id.clone(), tabs: layout.0, active: layout.1 }));
                }
            }
            // Placed by the page itself.
            ChatIntent::OpenIn { .. } | ChatIntent::OpenRolled { .. } | ChatIntent::PaneSplit { .. } | ChatIntent::PaneClose { .. } | ChatIntent::PaneWidget { .. }
            | ChatIntent::ChangePane { .. } | ChatIntent::OpenBox(_) | ChatIntent::ClearView { .. } | ChatIntent::ShowAnother { .. } | ChatIntent::MovePane { .. } | ChatIntent::LockPane { .. } | ChatIntent::Act(_) | ChatIntent::FolderPicked { .. } | ChatIntent::OpenBeside { .. } | ChatIntent::OpenGitView { .. } | ChatIntent::OpenCopy { .. } | ChatIntent::NewChatIn { .. } | ChatIntent::ViewFolder { .. } | ChatIntent::RevealFolder { .. } | ChatIntent::FolderSettings { .. } | ChatIntent::ChooseFolder { .. } | ChatIntent::OpenInCode { .. } | ChatIntent::PictureInCode { .. } | ChatIntent::AddFolder { .. } | ChatIntent::RemoveFolder { .. }
            | ChatIntent::OpenSettings { .. } | ChatIntent::EditProject(_) | ChatIntent::ShowSubagent { .. } | ChatIntent::OpenBranch { .. }
            | ChatIntent::DeleteProject { confirmed: false, .. } | ChatIntent::OpenServices { .. } => {}
            // Deleted for every window, once, by the host.
            ChatIntent::DeleteProject { id, confirmed: true, stop_services } => out.send(&PageToHost::Project(chat::wire::ProjectOp::Delete { id, stop_services })),
            ChatIntent::ListFolder { path, listed } => out.send(&PageToHost::FolderListed { path, listed }),
            // Settings: the host keeps them and tells every page; nothing restarts.
            ChatIntent::SetSettings(s) => {
                // Sent per key, with the revision this page last read (Stage 1 of the settings format);
                // applied here at once, so a second change made before the host's answer builds on it.
                let (changes, base_rev) = {
                    let now = settings.peek();
                    (chat::wire::settings_changes(&now.settings, &s), now.rev)
                };
                {
                    let mut w = settings.write();
                    w.settings = s;
                    w.refused = None;
                }
                if !changes.is_empty() {
                    out.request(Waiting::Settings, |id| PageToHost::SetSettings { id, request: chat::wire::SetSettings { base_rev, changes } });
                }
            }
            ChatIntent::SetAllowedHosts(hosts) => {
                settings.write().refused = None;
                out.request(Waiting::Settings, |id| PageToHost::SetAllowedHosts { id, request: chat::wire::SetAllowedHosts { hosts } });
            }
            ChatIntent::SetFolderPrefs { folder, subagents, tools } => out.send(&PageToHost::SetFolderPrefs { folder, subagents, tools }),
            ChatIntent::CheckAgents => out.send(&PageToHost::CheckAgents),
            ChatIntent::SearchMachine { query } => {
                let q = query.trim().to_owned();
                *found_query.borrow_mut() = q.clone();
                out.request(Waiting::Found(q), |id| PageToHost::Recent {
                    id,
                    request: chat::wire::RecentRequest { offset: 0, limit: 60, query: query.trim().to_owned(), folders: None, kind: None },
                });
            }
            ChatIntent::LoadFolderRows { folders } => {
                out.request(Waiting::FolderRows, |id| PageToHost::Recent {
                    id,
                    request: chat::wire::RecentRequest { offset: 0, limit: 500, query: String::new(), folders: Some(folders), kind: None },
                });
            }
            ChatIntent::LoadRecent { offset, query, folders, kind } => {
                let key = (query.trim().to_owned(), folders, kind);
                let changed = *recent_filter.borrow() != key;
                if changed {
                    *recent_filter.borrow_mut() = key.clone();
                    recent_gen.set(recent_gen.get() + 1);
                    recent_loading.set(None);
                }
                // One page at a time; a refresh from the top asks for as many rows as are shown.
                if recent_loading.get() == Some(offset) {
                    return;
                }
                recent_loading.set(Some(offset));
                let limit = if offset == 0 && !changed { recent.peek().as_ref().map(|r| r.rows.len() as u32).unwrap_or(0).clamp(150, 500) } else { 150 };
                let g = recent_gen.get();
                out.request(Waiting::Recent(offset, g), |id| PageToHost::Recent { id, request: chat::wire::RecentRequest { offset, limit, query: key.0, folders: key.1, kind: key.2 } });
            }
            ChatIntent::ImportChat { source, id: sid } => {
                notice.set(Some("Bringing it in and starting it…".into()));
                subagent.set(None);
                open.set(None);
                out.request(Waiting::Import, |id| PageToHost::Import { id, source, session_id: sid });
            }
            ChatIntent::BringIn { source, id: sid, .. } => {
                out.request(Waiting::BringIn, |id| PageToHost::BringIn { id, source, session_id: sid });
            }
            ChatIntent::GetRecent { .. } | ChatIntent::RemoveFromProject { .. } | ChatIntent::UndoRemove { .. } | ChatIntent::KeepReview { .. } | ChatIntent::SetPrivate { .. } => {}
            ChatIntent::OpenReadOnly { row } => {
                let (source, sid) = (row.source.clone(), row.id.clone());
                out.request(Waiting::ReadOnly(row), |id| PageToHost::ReadOnly { id, source, session_id: sid });
            }
            ChatIntent::ForkChat { session_id } => {
                let name = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).map(|e| e.shown_name()).unwrap_or_default();
                notice.set(Some(format!("Forking {name}…")));
                let sid = session_id.0.to_string();
                out.request(Waiting::Fork(session_id), |id| PageToHost::Fork { id, session_id: sid });
            }
            ChatIntent::StartChat { session_id } => {
                notice.set(Some("Starting…".into()));
                let sid = session_id.0.to_string();
                out.request(Waiting::Resume(session_id), |id| PageToHost::Resume { id, session_id: sid });
            }
            ChatIntent::Open { session_id } => {
                // A session from before a reload or a restart gets its log and its newest history page.
                let entry = sessions.peek().sessions.iter().find(|e| e.session_id == session_id).cloned();
                let log = match (log_of(&session_id), entry) {
                    (Some(l), _) => Some(l),
                    (None, Some(e)) => Some(ensure_log(&e)),
                    _ => None,
                };
                if let Some(log) = log {
                    subagent.set(None);
                    open.set(Some(log));
                                    *open_tick.write() += 1;
                }
            }
            ChatIntent::LoadOlder { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    if *log.loading_older.peek() || !*log.has_more.peek() {
                        return;
                    }
                    let mut l = log.loading_older;
                    l.set(true);
                    let before = *log.oldest_seq.peek();
                    out.history(&session_id, Hist::Older, before, None, PAGE);
                }
            }
            ChatIntent::Rehydrate { session_id, row_id, from, to } => {
                let limit = (to.saturating_sub(from) + 1).min(2000) as u32;
                out.history(&session_id, Hist::Rehydrate(row_id), None, Some(from), limit);
            }
            ChatIntent::KeyLog(line) => out.send(&PageToHost::KeyLog { line }),
            ChatIntent::ListDirs { path, hidden } => {
                dirs_create_err.set(None);
                let n = dirs_asked.get() + 1;
                dirs_asked.set(n);
                out.request(Waiting::Dirs(n), |id| PageToHost::ListDirs { id, request: chat::wire::ListDirs { path, hidden } });
            }
            ChatIntent::CreateDir { parent, name, hidden } => {
                dirs_create_err.set(None);
                dirs_create_busy.set(true);
                let n = dirs_asked.get() + 1;
                dirs_asked.set(n);
                out.request(Waiting::CreateDir(n), |id| PageToHost::CreateDir {
                    id,
                    request: chat::wire::CreateDir { parent, name, hidden },
                });
            }
            ChatIntent::StartDictation
            | ChatIntent::StartDictationIn { .. }
            | ChatIntent::StartFieldDictation { .. } => {
                if dictation.peek().listening {
                    return;
                }
                let target_session = match &intent {
                    ChatIntent::StartDictationIn { session_id, pane } => Some((session_id.clone(), pane.clone())),
                    _ => None,
                };
                let target_field = match &intent {
                    ChatIntent::StartFieldDictation { target_id } => Some(*target_id),
                    _ => None,
                };
                let queue_on = true;
                let g = dictation_id.get() + 1;
                dictation_id.set(g);
                // No model chosen (Settings › Dictation): no microphone, nothing sent; the composer
                // (or field pill) says to choose one, with a link there, for a while.
                if !chat::wire::SpeechTo::of(&settings.peek().settings).chosen() {
                    dictation.set(Dictation { needs_model: true, generation: g, ..Default::default() });
                    if let Some(tid) = target_field {
                        field_dict_ui.write().needs_model_target = Some(tid);
                    }
                    spawn(async move {
                        chat::clock::sleep_ms(12_000).await;
                        if dictation.peek().generation == g && dictation.peek().needs_model {
                            dictation.write().needs_model = false;
                            if field_dict_ui.peek().needs_model_target == target_field {
                                field_dict_ui.write().needs_model_target = None;
                            }
                        }
                    });
                    return;
                }
                if queue_on {
                    if let Some((ref sid, ref pane_id)) = target_session {
                        let base = log_of(sid).map(|l| {
                            l.dictation_base
                                .peek()
                                .as_ref()
                                .map(|(anc, _)| anc.clone())
                                .unwrap_or_else(|| {
                                    let t = l.draft.peek().text.clone();
                                    let len = t.len();
                                    chat::dictation_queue::DictationAnchor::caret(t, len)
                                })
                        });
                        let st = dictation_queues.borrow_mut().start_job(
                            g,
                            sid.clone(),
                            Some(pane_id.clone()),
                            base.clone(),
                        );
                        if let Some(log) = log_of(sid) {
                            if let Some(revert_anc) = st.revert_draft_to {
                                log.edit_draft(|d| d.text = revert_anc.orig.clone());
                                log.set_dictation_selection(revert_anc.start, revert_anc.end, true);
                            }
                            let mut b = log.dictation_base;
                            if dictation_queues.borrow().pending_for(sid) == 0 {
                                b.set(base.map(|anc| (anc, g)));
                            } else {
                                b.set(None);
                            }
                            let mut e = log.dictation_error;
                            e.set(None);
                        }
                        let mut fu = field_dict_ui.write();
                        fu.active_target = None;
                        fu.needs_model_target = None;
                    } else if let Some(tid) = target_field {
                        let base = chat::field_dictation::lookup_element(tid)
                            .and_then(|el| chat::field_dictation::read_field_anchor(&el));
                        let st = field_dictation_queues.borrow_mut().start_job(g, tid, base);
                        if let Some(revert_anc) = st.revert_draft_to {
                            chat::field_dictation::revert_field_to_anchor(tid, &revert_anc);
                        }
                        let mut fu = field_dict_ui.write();
                        fu.active_target = Some(tid);
                        fu.active_generation = g;
                        fu.needs_model_target = None;
                        fu.error_by_target.remove(&tid);
                    }
                }
                let fast_start = registry.peek().dev_flags.on(chat::wire::devflags::DICTATION_FAST_START);
                let hotkey_label = if fast_start {
                    settings.peek().settings.dictation_hotkey.kbd_label()
                } else {
                    "hold Space".to_owned()
                };
                // Back-to-back clip race safety (`dictation-fast-start`): if a previous clip's
                // worklet tail flush is still pending, cancel its timer synchronously, detach its
                // port, bump `engine.active_gen` so it cannot suspend `AudioContext`, and send
                // `DictationStop(prev, false)` strictly BEFORE `DictationStart(g)`.
                let engine_gen = if fast_start {
                    let next_eg = fast_engine.borrow_mut().bump_gen();
                    if let Some(prev) = pending_stop_flush.borrow_mut().take() {
                        flush_seq.set(flush_seq.get().wrapping_add(1));
                        let prev_g = prev.generation;
                        prev.finish(&fast_engine.borrow());
                        out.send(&PageToHost::DictationStop { id: prev_g, discard: false });
                    }
                    next_eg
                } else {
                    0
                };
                dictation.set(Dictation { listening: true, asking: true, generation: g, ..Default::default() });
                out.send(&PageToHost::DictationStart { id: g });
                let (link, mic, tx) = (out.link.clone(), mic.clone(), level_tx.clone());
                let (fast_engine_open, fast_mic_open) = (fast_engine.clone(), fast_mic.clone());
                let stopped_released = stopped_released.clone();
                let dq_open = dictation_queues.clone();
                let fdq_open = field_dictation_queues.clone();
                let logs_open = logs.clone();
                if fast_start {
                    spawn(async move {
                        chat::clock::sleep_ms(800).await;
                        if dictation.peek().listening && dictation.peek().generation == g && dictation.peek().asking && !dictation.peek().receiving_audio {
                            dictation.write().slow_open = true;
                        }
                    });
                }
                spawn(async move {
                    let Some(link) = link else { return };
                    if fast_start {
                        match FastMic::open(fast_engine_open.clone(), engine_gen, g, link.clone(), tx).await {
                            Ok(m) => {
                                if dictation.peek().listening && dictation.peek().generation == g {
                                    *fast_mic_open.borrow_mut() = Some(m);
                                    let mut w = dictation.write();
                                    w.asking = false;
                                    w.slow_open = false;
                                } else {
                                    m.close_immediate(&fast_engine_open.borrow());
                                    let released = stopped_released.get() == Some(g) && dictation.peek().generation == g;
                                    if queue_on {
                                        let (sid, drained) = dq_open.borrow_mut().abort_job(g);
                                        if let Some(sid) = sid {
                                            if let Some(log) = logs_open.borrow().get(&sid).copied() {
                                                apply_dictation_drain(
                                                    log,
                                                    drained,
                                                    dq_open.borrow().pending_for(&sid),
                                                );
                                            }
                                        } else {
                                            let (tid, fdrained) = fdq_open.borrow_mut().abort_job(g);
                                            if let Some(tid) = tid {
                                                let pending = fdq_open.borrow().pending_for(tid);
                                                chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                                            }
                                        }
                                    }
                                    if released && registry.peek().dev_flags.on(chat::wire::devflags::MIC_OPENED_TOO_LATE) {
                                        dictation.write().opened_late = true;
                                        spawn(async move {
                                            chat::clock::sleep_ms(8_000).await;
                                            if dictation.peek().generation == g && dictation.peek().opened_late {
                                                dictation.write().opened_late = false;
                                            }
                                        });
                                    }
                                }
                            }
                            Err(e) if e == "superseded" => {
                                // Stopped or superseded before open resolved; tracks already stopped synchronously.
                                let released = stopped_released.get() == Some(g) && dictation.peek().generation == g;
                                if queue_on {
                                    let (sid, drained) = dq_open.borrow_mut().abort_job(g);
                                    if let Some(sid) = sid {
                                        if let Some(log) = logs_open.borrow().get(&sid).copied() {
                                            apply_dictation_drain(
                                                log,
                                                drained,
                                                dq_open.borrow().pending_for(&sid),
                                            );
                                        }
                                    } else {
                                        let (tid, fdrained) = fdq_open.borrow_mut().abort_job(g);
                                        if let Some(tid) = tid {
                                            let pending = fdq_open.borrow().pending_for(tid);
                                            chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                                        }
                                    }
                                }
                                if released && registry.peek().dev_flags.on(chat::wire::devflags::MIC_OPENED_TOO_LATE) {
                                    dictation.write().opened_late = true;
                                    spawn(async move {
                                        chat::clock::sleep_ms(8_000).await;
                                        if dictation.peek().generation == g && dictation.peek().opened_late {
                                            dictation.write().opened_late = false;
                                        }
                                    });
                                }
                            }
                            Err(e) => {
                                link.send(&PageToHost::DictationStop { id: g, discard: true });
                                let formatted = chat::dictation::format_open_error(&e, &hotkey_label);
                                if queue_on {
                                    let (sid, drained) = dq_open.borrow_mut().abort_job(g);
                                    if let Some(sid) = sid {
                                        if let Some(log) = logs_open.borrow().get(&sid).copied() {
                                            apply_dictation_drain(
                                                log,
                                                drained,
                                                dq_open.borrow().pending_for(&sid),
                                            );
                                        }
                                    } else {
                                        let (tid, fdrained) = fdq_open.borrow_mut().abort_job(g);
                                        if let Some(tid) = tid {
                                            let pending = fdq_open.borrow().pending_for(tid);
                                            chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                                            let mut fu = field_dict_ui.write();
                                            fu.error_by_target.insert(tid, formatted.clone());
                                            if fu.active_generation == g {
                                                fu.active_target = None;
                                                fu.hold_talking = false;
                                            }
                                        }
                                    }
                                }
                                let mut w = dictation.write();
                                w.listening = false;
                                w.asking = false;
                                w.receiving_audio = false;
                                w.slow_open = false;
                                w.error = Some(formatted);
                            }
                        }
                        return;
                    }
                    match Mic::open(link.clone(), g, tx).await {
                        Ok(m) => {
                            // Stopped (key up, Esc) while the browser was still asking: close at once.
                            if dictation.peek().listening && dictation.peek().generation == g {
                                *mic.borrow_mut() = Some(m);
                                dictation.write().asking = false;
                            } else {
                                m.close();
                                // Released (not cancelled) before the microphone opened: nothing was recorded, and
                                // with `mic-opened-too-late` on, the pane says so.
                                let released = stopped_released.get() == Some(g) && dictation.peek().generation == g;
                                if queue_on {
                                    let (sid, drained) = dq_open.borrow_mut().abort_job(g);
                                    if let Some(sid) = sid {
                                        if let Some(log) = logs_open.borrow().get(&sid).copied() {
                                            apply_dictation_drain(
                                                log,
                                                drained,
                                                dq_open.borrow().pending_for(&sid),
                                            );
                                        }
                                    } else {
                                        let (tid, fdrained) = fdq_open.borrow_mut().abort_job(g);
                                        if let Some(tid) = tid {
                                            let pending = fdq_open.borrow().pending_for(tid);
                                            chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                                        }
                                    }
                                }
                                if released && registry.peek().dev_flags.on(chat::wire::devflags::MIC_OPENED_TOO_LATE) {
                                    dictation.write().opened_late = true;
                                    spawn(async move {
                                        chat::clock::sleep_ms(8_000).await;
                                        if dictation.peek().generation == g && dictation.peek().opened_late {
                                            dictation.write().opened_late = false;
                                        }
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            link.send(&PageToHost::DictationStop { id: g, discard: true });
                            let formatted = chat::dictation::format_open_error(&e, &hotkey_label);
                            if queue_on {
                                let (sid, drained) = dq_open.borrow_mut().abort_job(g);
                                if let Some(sid) = sid {
                                    if let Some(log) = logs_open.borrow().get(&sid).copied() {
                                        apply_dictation_drain(
                                            log,
                                            drained,
                                            dq_open.borrow().pending_for(&sid),
                                        );
                                    }
                                } else {
                                    let (tid, fdrained) = fdq_open.borrow_mut().abort_job(g);
                                    if let Some(tid) = tid {
                                        let pending = fdq_open.borrow().pending_for(tid);
                                        chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                                        let mut fu = field_dict_ui.write();
                                        fu.error_by_target.insert(tid, formatted.clone());
                                        if fu.active_generation == g {
                                            fu.active_target = None;
                                            fu.hold_talking = false;
                                        }
                                    }
                                }
                            }
                            let mut w = dictation.write();
                            w.listening = false;
                            w.asking = false;
                            w.error = Some(formatted);
                        }
                    }
                });
            }
            ChatIntent::DictationTaken { generation } => {
                if dictation.peek().generation == generation && !dictation.peek().taken {
                    let mut w = dictation.write();
                    w.taken = true;
                    w.done = false;
                    w.text.clear();
                }
            }
            ChatIntent::DismissDictationError { session_id } => {
                dictation.write().error = None;
                if let Some(sid) = session_id {
                    if let Some(log) = log_of(&sid) {
                        let mut e = log.dictation_error;
                        e.set(None);
                    }
                }
            }
            ChatIntent::DismissFieldDictationError { target_id } => {
                dictation.write().error = None;
                let mut fu = field_dict_ui.write();
                if let Some(tid) = target_id {
                    fu.error_by_target.remove(&tid);
                } else {
                    fu.error_by_target.clear();
                }
            }
            ChatIntent::StopDictation { discard } => {
                let fast_start = registry.peek().dev_flags.on(chat::wire::devflags::DICTATION_FAST_START);
                let g = dictation.peek().generation;
                let was_asking = dictation.peek().asking;
                // Stopped by a release while the browser was still opening the microphone.
                stopped_released.set((!discard && was_asking).then_some(g));
                if fast_start {
                    if let Some(m) = fast_mic.borrow_mut().take() {
                        if discard {
                            // Synchronous track.stop() FIRST, immediate teardown.
                            m.close_immediate(&fast_engine.borrow());
                            out.send(&PageToHost::DictationStop { id: g, discard: true });
                        } else {
                            // Zero-hot-mic: tracks stop synchronously FIRST; give AudioWorklet
                            // ~25 ms to flush the final partial < 1024 sample tail before sending
                            // DictationStop (cancelled synchronously if a back-to-back Start arrives).
                            let tok = flush_seq.get().wrapping_add(1);
                            flush_seq.set(tok);
                            let pending = m.begin_stop_flush(tok);
                            if let Some(prev) = pending_stop_flush.borrow_mut().replace(pending) {
                                let prev_g = prev.generation;
                                prev.finish(&fast_engine.borrow());
                                out.send(&PageToHost::DictationStop { id: prev_g, discard: false });
                            }
                            let pending_slot = pending_stop_flush.clone();
                            let flush_seq_c = flush_seq.clone();
                            let fast_engine_c = fast_engine.clone();
                            let out_c = out.clone();
                            spawn(async move {
                                chat::clock::sleep_ms(25).await;
                                if flush_seq_c.get() != tok {
                                    return;
                                }
                                if let Some(p) = pending_slot.borrow_mut().take() {
                                    let pg = p.generation;
                                    p.finish(&fast_engine_c.borrow());
                                    out_c.send(&PageToHost::DictationStop { id: pg, discard: false });
                                }
                            });
                        }
                    } else {
                        // Still opening mic (or already closed): bump engine_gen so any in-flight
                        // FastMic::open stops its stream tracks synchronously when it resolves.
                        fast_engine.borrow_mut().bump_gen();
                        out.send(&PageToHost::DictationStop { id: g, discard });
                    }
                } else {
                    if let Some(m) = mic.borrow_mut().take() {
                        m.close();
                    }
                    out.send(&PageToHost::DictationStop { id: g, discard });
                }
                let (sid, drained) = dictation_queues.borrow_mut().stop_recording(g, discard || was_asking);
                if let Some(sid) = sid {
                    if let Some(log) = log_of(&sid) {
                        apply_dictation_drain(
                            log,
                            drained,
                            dictation_queues.borrow().pending_for(&sid),
                        );
                    }
                } else {
                    let (tid, revert_anc, fdrained) = field_dictation_queues.borrow_mut().stop_recording(g, discard || was_asking);
                    if let Some(tid) = tid {
                        if let Some(anc) = revert_anc {
                            chat::field_dictation::revert_field_to_anchor(tid, &anc);
                        }
                        let pending = field_dictation_queues.borrow().pending_for(tid);
                        chat::field_dictation::apply_field_drain(tid, fdrained, pending, field_dict_ui);
                    }
                }
                {
                    let mut fu = field_dict_ui.write();
                    if fu.active_generation == g {
                        fu.active_target = None;
                        fu.hold_talking = false;
                    }
                }
                let mut w = dictation.write();
                w.listening = false;
                w.asking = false;
                w.receiving_audio = false;
                w.slow_open = false;
                w.level = 0.0;
                w.discarded = discard;
                if discard {
                    w.text.clear();
                    w.done = false;
                }
            }
            ChatIntent::Answer { session_id, tool_call_id, request_id, option_id } => {
                if let Some(list) = gates.borrow_mut().get_mut(&session_id) {
                    list.retain(|(rid, r)| *rid != request_id && r.tool_call.tool_call_id.0.as_ref() != tool_call_id);
                }
                tray_gates.write().retain(|g| g.request_id != request_id && !(g.session_id == session_id && g.tool_call_id == tool_call_id));
                if let Some(log) = log_of(&session_id) {
                    log.answered(&tool_call_id, &option_id);
                }
                out.send(&PageToHost::PermissionAnswer {
                    id: request_id,
                    response: RequestPermissionResponse::new(RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))),
                });
            }
            ChatIntent::AnswerPioneer { session_id, tool_call_id, request_id, option_id, mask, rules, host_auth, grant_scope, folder_grant_choice } => {
                if let Some(list) = gates.borrow_mut().get_mut(&session_id) {
                    list.retain(|(rid, r)| *rid != request_id && r.tool_call.tool_call_id.0.as_ref() != tool_call_id);
                }
                tray_gates.write().retain(|g| g.request_id != request_id && !(g.session_id == session_id && g.tool_call_id == tool_call_id));
                if let Some(log) = log_of(&session_id) {
                    log.answered(&tool_call_id, &option_id);
                }
                let mut meta = mask.to_meta();
                if !rules.is_empty() {
                    wire::perms::rules_to_meta(&rules, &mut meta);
                }
                if option_id == wire::perms::BREAK_GLASS_ID {
                    if let Some(pw) = host_auth.filter(|s| !s.is_empty()) {
                        meta.insert(wire::perms::BREAK_GLASS_SECRET_META.into(), serde_json::Value::String(pw));
                    }
                }
                if option_id == wire::perms::ALWAYS_ALLOW_ID {
                    if let Some(gs) = grant_scope {
                        if let Ok(v) = serde_json::to_value(&gs) {
                            meta.insert(wire::perms::GRANT_SCOPE_META.into(), v);
                        }
                    }
                }
                if matches!(
                    option_id.as_str(),
                    wire::perms::FOLDER_GRANT_ALLOW_ID
                        | wire::perms::FOLDER_GRANT_RESTART_ID
                        | wire::perms::FOLDER_GRANT_SAVE_DENY_ID
                ) {
                    if let Some(choice) = folder_grant_choice {
                        if let Ok(v) = serde_json::to_value(&choice) {
                            meta.insert(wire::perms::FOLDER_GRANT_CHOICE_META.into(), v);
                        }
                    }
                }
                out.send(&PageToHost::PermissionAnswer {
                    id: request_id,
                    response: RequestPermissionResponse::new(RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))).meta(meta),
                });
            }
            ChatIntent::SetMode { session_id, mode_id } => {
                out.request(Waiting::Other, |id| PageToHost::SetMode { id, request: SetSessionModeRequest::new(session_id, mode_id) });
            }
            ChatIntent::SetConfigOption { session_id, config_id, value } => {
                if let Some(log) = log_of(&session_id) {
                    let mut ce = log.config_error;
                    ce.set(None);
                }
                out.request(Waiting::SetConfigOption(session_id.clone()), |id| PageToHost::SetConfigOption {
                    id,
                    request: SetSessionConfigOptionRequest::new(session_id, config_id, SessionConfigValueId::new(value)),
                });
            }
            ChatIntent::DismissConfigError { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    let mut ce = log.config_error;
                    ce.set(None);
                }
            }
            ChatIntent::Revoke { rule_id } => out.request(Waiting::Other, |id| PageToHost::Revoke { id, rule_id }),
            ChatIntent::SetStartMode { folder, agent, mode } => {
                out.request(Waiting::Other, |id| PageToHost::SetStartMode { id, request: SetStartMode { folder, agent, mode } })
            }
            // Only a chat whose agent keeps snapshots the host reads (Alt R, Open…, /review): else nothing, never
            // a "No file changed yet" that would be wrong (0.1.0).
            ChatIntent::OpenReview { session_id }
                if !sessions.peek().sessions.iter().find(|e| e.session_id == session_id).is_some_and(|e| registry.peek().agents.iter().any(|a| a.id == e.agent && a.reviews)) => {}
            ChatIntent::OpenReview { session_id } => {
                out.request(Waiting::Review, |id| PageToHost::Review { id, session_id: session_id.0.to_string() })
            }
            ChatIntent::CloseReview => review.set(None),
            ChatIntent::ReviewDecide { session_id, path, accept } => out.request(Waiting::Review, |id| PageToHost::ReviewDecide {
                id,
                request: ReviewDecide { session_id: session_id.0.to_string(), path, accept },
            }),
            ChatIntent::OpenInEditor { path } => out.send(&PageToHost::OpenInEditor { path, line: None }),
            // The page places it (a Code view to the right); nothing goes to the host.
            ChatIntent::OpenFileRight { .. } | ChatIntent::OpenInBrowser { .. } | ChatIntent::BrowserStep { .. } | ChatIntent::OwnTab { .. } => {}
            ChatIntent::OpenFile { session_id, rel, abs, line, editor } => {
                // A page the browser shows opens in a tab, served from the session's folder; the
                // rest, or any Alt-click, opens in the editor at the line.
                if !editor && browser_shows(&rel) {
                    if let Some(w) = web_sys::window() {
                        let url = chat::link::auth_asset_url_now(&file_url(&session_id, &rel));
                        let _ = w.open_with_url_and_target(&url, "_blank");
                    }
                } else {
                    out.send(&PageToHost::OpenInEditor { path: abs, line });
                }
            }
            ChatIntent::OpenSubagent { session_id } => {
                if let Some(log) = log_of(&session_id) {
                    subagent.set(Some(log));
                }
            }
            ChatIntent::CloseSubagent => subagent.set(None),
            ChatIntent::DismissSubagents { session_id, children } => {
                // Dismissing the sub-agent shown full width goes back to its parent's thread.
                let shown = (*subagent.peek()).map(|l| l.entry.peek().session_id.0.to_string());
                if shown.is_some_and(|s| children.contains(&s)) {
                    subagent.set(None);
                }
                out.send(&PageToHost::DismissSubagents { session_id: session_id.0.to_string(), children });
            }
            // Handled by the page itself.
            ChatIntent::OpenPicker | ChatIntent::PickIcon { .. } | ChatIntent::FloatPane { .. } => {}
        }
    };

    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        doc.set_title("Pioneer Engine");
    }
    rsx! {
        document::Stylesheet { href: TAILWIND }
        document::Link { rel: "icon", r#type: "image/svg+xml", href: FAVICON }
        document::Link { rel: "alternate icon", href: FAVICON_ICO }
        document::Link { rel: "apple-touch-icon", href: APPLE_TOUCH_ICON }
        document::Script { src: SAFESHARE_JS }
        chat::components::confirm::ConfirmDock {}
        ChatPage { registry, sessions, folders, settings, open, subagent, review, link: link_state, notice, dictation, dirs, recent, folder_rows, found, workspace, log_index, open_tick, open_beside, on_intent }
    }
}

/// A read-only conversation (a harness talk, a Zed thread) as a log the panes draw.
fn read_only_log(row: &chat::wire::RecentRow, events: &[chat::wire::HistoryEvent]) -> SessionLog {
    let entry = SessionEntry {
        session_id: SessionId::new(format!("{}:{}", row.source, row.id)),
        // A chat's earlier branch is its chat's agent's; other read-only rows their source's.
        agent: row.entry.as_ref().filter(|_| row.source == "branch").map(|e| e.agent.clone()).unwrap_or_else(|| chat::wire::AgentId(row.source.clone())),
        kind: row.kind,
        folder: row.folder.clone(),
        title: Some(row.title.clone()),
        state: chat::wire::SessionState::Closed,
        updated_at: row.updated_at.clone(),
        modes: None,
        subagents: vec![],
        config_options: None,
        usage: None,
        commands: vec![],
        name: None,
        archived_at: None,
        elsewhere: None,
        steering: None,
        prompt_caps: None,
        parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, ran_in: None, held: None, runtime_posture: None,
    };
    let log = SessionLog::new(entry);
    let mut ro = log.read_only;
    ro.set(Some(row.note.clone().unwrap_or_else(|| "it can't be continued here".into())));
    log.load_events(events, false);
    log
}

/// A pane's chat that can't be shown: an empty read-only log whose bar says why.
fn stub_log(sid: &SessionId, why: String) -> SessionLog {
    let entry = SessionEntry {
        session_id: sid.clone(),
        agent: chat::wire::AgentId("missing".into()),
        kind: chat::agents::no_agent(),
        folder: chat::wire::Folder { path: String::new(), name: String::new(), display: String::new(), branch: None },
        title: Some("Not available".into()),
        state: chat::wire::SessionState::Closed,
        updated_at: String::new(),
        modes: None,
        subagents: vec![],
        config_options: None,
        usage: None,
        commands: vec![],
        name: None,
        archived_at: None,
        elsewhere: None,
        steering: None,
        prompt_caps: None,
        parent: None, tasks: vec![], agent_session: None, branches: vec![], icon: None, keep_running: false, chosen: Default::default(), commands_ref: None, options_ref: None, ran_in: None, held: None, runtime_posture: None,
    };
    let log = SessionLog::new(entry);
    let mut ro = log.read_only;
    ro.set(Some(why));
    log
}

/// Apply drained FIFO voice dictation events to `log`, updating `draft.text`, clearing stale base/error
/// state, signaling the exact post-commit UTF-8 byte caret position to mounted composers, and updating
/// `dictation_pending`.
fn apply_dictation_drain(
    log: SessionLog,
    drained: Vec<chat::dictation_queue::DrainEvent>,
    pending: usize,
) {
    let mut committed_caret: Option<(usize, usize, bool)> = None;
    for ev in drained {
        match ev {
            chat::dictation_queue::DrainEvent::Commit { id, text, base, interim_applied } => {
                let mut res_caret = None;
                log.edit_draft(|dr| {
                    let res = chat::dictation_queue::splice_or_append_with_caret(
                        &dr.text,
                        &text,
                        base.as_ref(),
                        interim_applied,
                    );
                    dr.text = res.text;
                    res_caret = Some((res.caret_byte, res.selection_end, res.spliced_at_anchor));
                });
                if let Some(c) = res_caret {
                    committed_caret = Some(c);
                }
                let mut b = log.dictation_base;
                if b.peek().as_ref().is_some_and(|(_, g)| *g == id) {
                    b.set(None);
                }
                let mut e = log.dictation_error;
                e.set(None);
            }
            chat::dictation_queue::DrainEvent::Failed { id, error, base, interim_applied } => {
                if interim_applied {
                    if let Some(anc) = base {
                        log.edit_draft(|dr| dr.text = anc.orig.clone());
                        committed_caret = Some((anc.start, anc.end, true));
                    }
                }
                let mut b = log.dictation_base;
                if b.peek().as_ref().is_some_and(|(_, g)| *g == id) {
                    b.set(None);
                }
                let mut e = log.dictation_error;
                e.set(Some(error));
            }
        }
    }
    if let Some((start_byte, end_byte, spliced_at_anchor)) = committed_caret {
        log.set_dictation_selection(start_byte, end_byte, spliced_at_anchor);
    }
    let mut p = log.dictation_pending;
    p.set(pending);
}
