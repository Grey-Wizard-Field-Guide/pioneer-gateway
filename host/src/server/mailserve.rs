//! Mail in the Gateway Service's state: the watcher's arrivals, the gate, delivery by the same
//! paths as the owner's own messages, filing, and the mail view's asks. The records and the folder's
//! plain functions are in `crate::mail`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol_schema::v1::SessionId;
use wire::HostToPage;

/// How long mail arriving for a working chat waits for more mail before it goes in, so a burst is one steer.
const MAIL_STEER_GATHER_MS: u64 = 500;
use wire::mail::{HeldMail, MailGrant, MailItem, MailList, MailMeta, MailOp, MailState, MailboxInfo, NoSenderMail};

use super::HostState;
use crate::mail::{self, Entry, Grant, Held, Mailbox};

/// What a chat's In shows for a message, from where the ledger says it stands.
fn status_words(e: Option<&Entry>, in_done: bool) -> String {
    match e.map(|e| (e.state.as_str(), e.why.as_str())) {
        Some(("queued", _)) => "waiting for this turn".into(),
        Some(("sent", _)) => "in this turn".into(),
        Some(("waiting", why)) if !why.is_empty() => format!("waiting: {why}"),
        Some(("waiting", _)) => "waiting".into(),
        Some(("held", _)) => "held for you".into(),
        Some(("refused", _)) => "refused".into(),
        Some(_) => "read".into(),
        None if in_done => "read".into(),
        None => "before the mailbox".into(),
    }
}

impl HostState {
    /// Every page's view of the mail.
    pub(super) fn mail_state(&self) -> MailState {
        let r = self.mail.lock().unwrap();
        let cfg = &self.mail_cfg;
        let names = self.project_names();
        let mailboxes = r
            .mailboxes
            .iter()
            .map(|m| MailboxInfo {
                name: m.name.clone(),
                session_id: m.chat.clone(),
                aliases: m.aliases.clone(),
                waiting: r.ledger.values().filter(|e| e.chat == m.chat && matches!(e.state.as_str(), "queued" | "waiting")).count() as u32,
                held: r.held.iter().filter(|h| h.chat == m.chat && h.decision.is_empty()).count() as u32,
            })
            .collect();
        let grants = r.grants.iter().map(|g| MailGrant { id: g.id.clone(), a: g.a.clone(), b: g.b.clone(), at: g.at.clone() }).collect();
        let held = r
            .held
            .iter()
            .filter(|h| h.decision.is_empty())
            .map(|h| {
                let path = cfg.folder.join(&h.key);
                let (header, words) = mail::read_message_in(&cfg.folder, &h.key).unwrap_or_default();
                let (sender_project, why) = self.held_why(&r, h, &names);
                HeldMail {
                    id: h.id.clone(),
                    mailbox: h.mailbox.clone(),
                    session_id: h.chat.clone(),
                    file: h.key.rsplit('/').next().unwrap_or(&h.key).to_owned(),
                    path: path.display().to_string(),
                    header,
                    words,
                    sender_project,
                    why,
                    at: h.at.clone(),
                }
            })
            .collect();
        let no_sender = r
            .no_sender_listed()
            .into_iter()
            .map(|(key, why)| {
                let file = key.rsplit('/').next().unwrap_or(&key).to_owned();
                // A delivered one is filed into done/ once its turn ends: read it there.
                let (rel, path) = if mail::read_message_in(&cfg.folder, &key).is_some() {
                    (key.clone(), cfg.folder.join(&key))
                } else {
                    (format!("done/{file}"), cfg.folder.join("done").join(&file))
                };
                let (header, words) = mail::read_message_in(&cfg.folder, &rel).unwrap_or_else(|| (Default::default(), format!("(no longer at {key} or in done/)")));
                NoSenderMail { key, file, path: path.display().to_string(), header, words, why }
            })
            .collect();
        MailState {
            delivers: cfg.delivers,
            why_not: cfg.why_not.clone(),
            folder: cfg.folder.display().to_string(),
            folder_from: cfg.folder_from.clone(),
            mailboxes,
            grants,
            held,
            no_sender,
            ledger_rev: r.rev,
        }
    }

    pub(crate) fn mail_changed(&self) {
        let _ = self.to_page.send(HostToPage::MailState(self.mail_state()));
    }

    fn project_names(&self) -> Vec<(String, String)> {
        self.workspace.lock().unwrap().store.projects.iter().map(|p| (p.id.clone(), p.name.clone())).collect()
    }

    /// The projects a chat is on the list of (ids), in the projects' order.
    fn projects_of(&self, chat: &str) -> Vec<String> {
        self.workspace.lock().unwrap().store.projects.iter().filter(|p| p.has(chat)).map(|p| p.id.clone()).collect()
    }

    /// Whether the chat's project is open in the Editor: a tab of one of its projects in the layout of a
    /// window an Editor page has open now.
    async fn project_open(&self, chat: &str) -> bool {
        let project_first = self.flag_on(wire::devflags::PROJECT_FIRST_WORKSPACES);
        let open: Vec<String> = self.open_windows.lock().unwrap().keys().cloned().collect();
        let needs_places = project_first
            && !self
                .workspace
                .lock()
                .unwrap()
                .store
                .projects
                .iter()
                .any(|p| p.has(chat));
        let places = if needs_places {
            let folder = self
                .sessions
                .read()
                .await
                .iter()
                .find(|e| e.session_id.0.as_ref() == chat)
                .map(|e| e.folder.path.clone())
                .unwrap_or_default();
            if folder.is_empty() {
                vec![]
            } else {
                tokio::task::spawn_blocking(move || {
                    let mut at = vec![folder.clone()];
                    if let Some(root) = crate::branches::root_of(std::path::Path::new(&folder))
                        .map(|r| r.display().to_string())
                    {
                        if root != folder {
                            at.push(root);
                        }
                    }
                    at
                })
                .await
                .unwrap_or_default()
            }
        } else {
            vec![]
        };
        let w = self.workspace.lock().unwrap();
        is_project_open(&w.store, &open, chat, &places, project_first)
    }

    /// A held message's sender project (when a grant could be made) and why it is held.
    fn held_why(&self, r: &mail::Records, h: &Held, names: &[(String, String)]) -> (Option<String>, String) {
        let name = |id: &str| names.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.to_owned());
        let Some(sender) = r.holder(&h.from) else { return (None, "no chat holds this mailbox".into()) };
        let theirs = self.projects_of(&sender.chat);
        let mine = self.projects_of(&h.chat);
        match (theirs.first(), mine.first()) {
            (None, _) => (None, "its chat is in no project".into()),
            (Some(_), None) => (None, "this chat is in no project".into()),
            (Some(t), Some(m)) => (Some(t.clone()), format!("{} · not granted with {}", name(t), name(m))),
        }
    }

    /// The mailbox folder, when this instance may write into it (it delivers).
    pub(crate) fn mail_folder_rw(&self) -> Option<&Path> {
        self.mail_cfg.delivers.then_some(self.mail_cfg.folder.as_path())
    }

    // ---- arrivals ----

    /// At start: messages a turn had (their turn is over now) are filed; then every mailbox's folder is
    /// read for mail that came while the Gateway Service was down.
    pub(super) async fn mail_start(self: &Arc<Self>) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let sent: Vec<String> = self.mail.lock().unwrap().ledger.iter().filter(|(_, e)| e.state == "sent").map(|(k, _)| k.clone()).collect();
        for k in sent {
            mail::file_done(&folder, &k);
            let chat = self.mail.lock().unwrap().ledger.get(&k).map(|e| e.chat.clone()).unwrap_or_default();
            self.mail.lock().unwrap().set(&k, "done", &chat, "");
        }
        // Mail queued for a chat when the Gateway stopped: no chat runs yet, so it waits again, and goes in (as
        // one message, after one start) once its chat may be started.
        let queued: Vec<String> = self.queues.lock().unwrap().iter().filter(|(_, v)| v.iter().any(|m| m.mail.is_some())).map(|(k, _)| k.clone()).collect();
        for chat in queued {
            self.mail_back_to_waiting(&SessionId::new(chat), "its chat starts");
        }
        // 0.1 has no gate ( specified): mail held before it goes in now, as if it had just arrived.
        self.held_recheck().await;
        self.mail_scan().await;
    }

    /// Every message in every held mailbox's folders, as if it had just appeared.
    pub(crate) async fn mail_scan(self: &Arc<Self>) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let names: Vec<String> = self.mail.lock().unwrap().mailboxes.iter().flat_map(|m| std::iter::once(m.name.clone()).chain(m.aliases.clone())).collect();
        //  (`mail-signed-by-its-mailbox`): mail in a folder no chat holds goes back to its sender, once (or is listed
        // for the owner when nobody sent it).
        {
            let flags = self.dev_flags_snapshot();
            let unheld = self.mail.lock().unwrap().unheld_mail(&folder, &flags);
            if !unheld.is_empty() {
                let _one = self.mail_lock.lock().await;
                for (key, name) in unheld {
                    self.mail_unheld(&folder, &key, &name);
                }
            }
        }
        for n in names {
            for (_, p) in mail::files(&folder, &format!("to-{n}")) {
                self.mail_arrived(p).await;
            }
        }
    }

    /// The watcher saw this path change: a new message, or a new mailbox folder.
    pub(crate) async fn mail_arrived(self: &Arc<Self>, path: PathBuf) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return };
        if meta.file_type().is_dir() {
            if path.parent() == Some(folder.as_path()) && path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("to-")) {
                let dir = path.file_name().unwrap().to_string_lossy().into_owned();
                for (_, p) in mail::files(&folder, &dir) {
                    Box::pin(self.mail_arrived(p)).await;
                }
            }
            return;
        }
        let Some((key, name, file)) = mail::key_of(&folder, &path) else { return };
        if !meta.file_type().is_file() {
            return;
        }
        let _one = self.mail_lock.lock().await;
        let (holder, seen) = {
            let r = self.mail.lock().unwrap();
            (r.holder(&name).cloned(), r.state_of(&key).map(str::to_owned))
        };
        // Held by no chat: it waits in the folder for that session's own watcher, as today; with
        // `mail-signed-by-its-mailbox` on it goes back to its sender once, and is still left where it is.
        let Some(holder) = holder else {
            self.mail_unheld(&folder, &key, &name);
            return;
        };
        if holder.paused && self.flag_on(wire::devflags::ROLL_AGENT_PREVIEW) {
            return;
        }
        let notice = seen.as_deref() == Some("notice");
        if seen.is_some() && !notice {
            return;
        }
        // Mail already in the folder when the chat took the mailbox (or alias watermark) is not delivered.
        if !notice && mail::message_ms_in(&folder, &key) + 2000 < holder.watermark_for(&name) {
            return;
        }
        let Some((header, words)) = mail::read_message_in(&folder, &key) else { return };
        // A mail whose header names no mailbox but whose file name does goes back to that sender,
        // once, and is not delivered.
        if !notice {
            let flags = self.dev_flags_snapshot();
            let what = self.mail.lock().unwrap().return_unsigned(&folder, &key, &holder.name, &header, &flags);
            match what {
                mail::Unsigned::Deliver => {}
                mail::Unsigned::ReturnedBefore => return,
                mail::Unsigned::Returned(p) => {
                    eprintln!("mail: {key} returned to its sender (its header names no mailbox), not delivered: {}", p.display());
                    self.mail_note_written(p);
                    return;
                }
            }
        }
        let sender = { self.mail.lock().unwrap().holder(&header.from).cloned() };
        // Bidirectional strict-Team comms gate: incoming ordinary mail addressed to a strict-Team
        // mailbox from an unlinked outside sender is held under `<state_dir>/team-mail/held/`
        // (never touching `HostState.mail.held`) and filed away from the shared inbox.
        if !notice {
            match crate::features::teams_comms::hold_incoming_legacy_mail_if_strict(
                self,
                sender.as_ref().map(|s| s.chat.as_str()),
                &holder.name,
                &holder.chat,
                &header,
                &words,
            ) {
                Ok(Some(held_id)) => {
                    eprintln!(
                        "mail: {key} held at strict-Team boundary ({held_id}) for {}",
                        holder.name
                    );
                    if let Some(f) = self.mail_folder_rw() {
                        mail::file_done(f, &key);
                    }
                    self.mail.lock().unwrap().set(&key, "held", &holder.chat, "strict team boundary");
                    self.mail_changed();
                    return;
                }
                Err(why) => {
                    eprintln!("mail: {key} withheld at strict-Team boundary: {why}");
                    self.mail.lock().unwrap().set(&key, "held", &holder.chat, &why);
                    self.mail_changed();
                    return;
                }
                Ok(None) => {}
            }
        }
        let theirs = sender.as_ref().map(|s| self.projects_of(&s.chat)).unwrap_or_default();
        let mine = self.projects_of(&holder.chat);
        let allowed = notice || mail::may_hear(&theirs, &mine, &self.mail.lock().unwrap());
        if !allowed {
            let h = Held {
                id: mail::file_safe(&format!("{name}--{}", file.trim_end_matches(".md"))),
                mailbox: name.clone(),
                chat: holder.chat.clone(),
                key: key.clone(),
                from: header.from.clone(),
                at: crate::now_rfc3339(),
                decision: String::new(),
                decided_at: String::new(),
            };
            {
                let mut r = self.mail.lock().unwrap();
                r.save_held(&h);
                r.held.retain(|x| x.id != h.id);
                r.held.push(h);
                r.set(&key, "held", &holder.chat, "");
            }
            eprintln!("mail: {key} held (from {}, not heard by {})", header.from, holder.name);
            self.mail_changed();
            return;
        }
        // A delivered mail signed with a name no chat holds: a reply to it would go nowhere. Listed for the owner
        // once; the mail itself goes in as before.
        if !notice {
            let flags = self.dev_flags_snapshot();
            let listed = {
                let mut r = self.mail.lock().unwrap();
                r.unknown_sender(&header.from, &flags).is_some_and(|why| r.list_no_sender(&key, &why))
            };
            if listed {
                eprintln!("mail: {key} has nobody to reply to (from {:?}); listed for the owner", header.from);
                self.mail_changed();
            }
        }
        let names = self.project_names();
        let project = theirs.first().and_then(|t| names.iter().find(|(i, _)| i == t).map(|(_, n)| n.clone()));
        let meta = MailMeta {
            mailbox: name,
            file,
            path: path.display().to_string(),
            header,
            words,
            project,
            sender_chat: sender.map(|s| s.chat),
        };
        self.mail_deliver(&key, &holder.chat, meta).await;
    }

    /// Mail the gate let through goes in the way the owner's own message would. A chat not running here is
    /// started once (a session exists once): its mail waits in its queue meanwhile and all of it goes
    /// in as one message once it has started. A chat another app holds is never opened: its mail waits.
    async fn mail_deliver(self: &Arc<Self>, key: &str, chat: &str, meta: MailMeta) {
        let sid = SessionId::new(chat.to_owned());
        let Some(entry) = self.sessions.read().await.iter().find(|e| e.session_id == sid).cloned() else { return };
        let mut run = self.run_state(&sid).await;
        // A fresh look at what runs elsewhere before anything would open it.
        let probes = crate::agent::of_kind(entry.kind).is_some_and(|d| d.elsewhere.is_some());
        if probes && matches!(run, super::RunState::NotRunning | super::RunState::Elsewhere(_)) {
            self.mark_elsewhere().await;
            run = self.run_state(&sid).await;
        }
        let wait = if entry.archived_at.is_some() {
            Some("archived".to_owned())
        } else if let super::RunState::Elsewhere(app) = &run {
            Some(format!("open in {app}"))
        } else if run == super::RunState::NotRunning && !self.project_open(chat).await {
            Some("project not open".to_owned())
        } else {
            None
        };
        if let Some(why) = wait {
            let changed = {
                let mut r = self.mail.lock().unwrap();
                let same = r.ledger.get(key).is_some_and(|e| e.state == "waiting" && e.why == why);
                if !same {
                    r.set(key, "waiting", chat, &why);
                }
                !same
            };
            if changed {
                eprintln!("mail: {key} waits for {chat} ({why})");
                self.mail_changed();
            }
            return;
        }
        //  (`mail-signed-by-its-mailbox`): the mail tells its chat the mailbox it holds and,
        //  when `from:` matches a real registered mailbox with an existing `to-<sender>/` folder,
        //  where to write the answer using the Gateway's canonical mailbox name (never raw header text).
        let (holds, reply_sender) = if self.signed_by_mailbox() {
            let r = self.mail.lock().unwrap();
            let holds = r.of_chat(chat).map(|m| m.name.clone());
            let reply_sender = (!meta.header.from.is_empty())
                .then(|| r.holder(&meta.header.from).map(|m| m.name.clone()))
                .flatten();
            (holds, reply_sender)
        } else {
            (None, None)
        };
        let flags = self.dev_flags_snapshot();
        let reply_to = self.mail_folder_rw().zip(reply_sender.as_deref());
        let text = mail::delivered_text_with_reply(&meta, holds.as_deref(), reply_to, &flags);
        if run == super::RunState::Running && self.takes_a_prompt(chat) {
            self.mail.lock().unwrap().set(key, "sent", chat, "");
            eprintln!("mail: {key} goes into {chat}");
            self.mail_changed();
            self.send_queued(&sid, text, vec![], Some(meta)).await;
            return;
        }
        let n = self.queue_ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("m{}-{n}", crate::workspace::now_ms());
        self.queues.lock().unwrap().entry(chat.to_owned()).or_default().push(wire::Queued { id, text, blocks: vec![], mid_turn: false, steer_id: None, mail: Some(meta) });
        self.mail.lock().unwrap().set(key, "queued", chat, "");
        self.queue_changed(chat);
        self.mail_changed();
        if run == super::RunState::Running {
            // Mail steers: it goes into the running turn as new information, as
            // "Tell it now" does, after a moment so mail arriving together goes in as one. An agent that takes
            // nothing mid-turn keeps it for the turn's end.
            eprintln!("mail: {key} goes into {chat}'s running turn");
            let first = self.mail_steer_pending.lock().unwrap().insert(chat.to_owned());
            if first {
                let me = self.clone();
                let chat = chat.to_owned();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(MAIL_STEER_GATHER_MS)).await;
                    me.mail_steer_pending.lock().unwrap().remove(&chat);
                    me.tell_now(&chat, true).await;
                });
            }
            return;
        }
        // Not running here: its one start (shared with any other start of it), then all its waiting mail.
        eprintln!("mail: {key} waits for {chat} to start");
        let me = self.clone();
        tokio::spawn(async move {
            // A start of its own: never sooner than its backoff after a failed one.
            match me.ensure_running_auto(&sid).await {
                Ok(()) => me.send_all_queued(&sid).await,
                Err(e) => me.mail_back_to_waiting(&sid, &format!("could not start: {}", super::error_words(&e))),
            }
        });
    }

    /// Deliver an authorized strict-Team message directly into the recipient chat's queue/turn
    /// without touching `HostState.mail` or the shared mailbox folder (strict isolation).
    pub(crate) async fn deliver_team_mail_message(
        self: &Arc<Self>,
        chat: &str,
        mailbox: &str,
        file: &str,
        path: &Path,
        header: wire::mail::MailHeader,
        words: String,
        sender_chat: Option<String>,
    ) -> bool {
        let sid = SessionId::new(chat.to_owned());
        let Some(entry) = self
            .sessions
            .read()
            .await
            .iter()
            .find(|e| e.session_id == sid)
            .cloned()
        else {
            return false;
        };
        if entry.archived_at.is_some() {
            return false;
        }
        let meta = MailMeta {
            mailbox: mailbox.to_owned(),
            file: file.to_owned(),
            path: path.display().to_string(),
            header,
            words,
            project: None,
            sender_chat,
        };
        let flags = self.dev_flags_snapshot();
        let text = mail::delivered_text(&meta, Some(mailbox), &flags);
        let run = self.run_state(&sid).await;
        if run == super::RunState::Running && self.takes_a_prompt(chat) {
            self.send_queued(&sid, text, vec![], Some(meta)).await;
            return true;
        }
        let n = self.queue_ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("tm{}-{n}", crate::workspace::now_ms());
        self.queues.lock().unwrap().entry(chat.to_owned()).or_default().push(wire::Queued {
            id,
            text,
            blocks: vec![],
            mid_turn: false,
            steer_id: None,
            mail: Some(meta),
        });
        self.queue_changed(chat);
        true
    }

    /// Whether `mail-signed-by-its-mailbox` is on.
    fn signed_by_mailbox(&self) -> bool {
        let flags = self.dev_flags_snapshot();
        mail::signed_by_mailbox(&flags)
    }

    /// Mail in `to-<name>/`, a folder no chat reads: back to its sender once, or listed for the owner when its
    /// `from:` names no mailbox. The mail itself is never moved, deleted or rewritten. Called under `mail_lock`.
    fn mail_unheld(self: &Arc<Self>, folder: &Path, key: &str, name: &str) {
        let flags = self.dev_flags_snapshot();
        let what = self.mail.lock().unwrap().unheld(folder, key, name, &flags);
        match what {
            mail::Unheld::Returned(p) => {
                eprintln!("mail: {key} returned to its sender (no chat reads to-{name}/): {}", p.display());
                self.mail_note_written(p);
            }
            mail::Unheld::Listed => {
                eprintln!("mail: {key} has nobody to return it to (no chat reads to-{name}/); listed for the owner");
                self.mail_changed();
            }
            mail::Unheld::Nothing => {}
        }
    }

    /// A returning note was written: the mail view changes, and the note goes in as it would on arrival.
    fn mail_note_written(self: &Arc<Self>, p: PathBuf) {
        self.mail_changed();
        let me = self.clone();
        tokio::spawn(async move { me.mail_arrived(p).await });
    }

    /// A chat's queued mail that could not go in (its chat did not start): back to waiting, with why.
    fn mail_back_to_waiting(&self, chat: &SessionId, why: &str) {
        let gone: Vec<MailMeta> = {
            let mut q = self.queues.lock().unwrap();
            let Some(v) = q.get_mut(chat.0.as_ref()) else { return };
            let (mail, rest): (Vec<wire::Queued>, Vec<wire::Queued>) = std::mem::take(v).into_iter().partition(|m| m.mail.is_some());
            *v = rest;
            mail.into_iter().filter_map(|m| m.mail).collect()
        };
        if gone.is_empty() {
            return;
        }
        for m in &gone {
            let k = Self::mail_key(m);
            self.mail.lock().unwrap().set(&k, "waiting", chat.0.as_ref(), why);
            eprintln!("mail: {k} waits for {} ({why})", chat.0);
        }
        self.queue_changed(chat.0.as_ref());
        self.mail_changed();
    }

    /// Mail waiting for its chat's project to open, or for the chat to be restored, goes in once it may.
    pub(super) async fn mail_retry_waiting(self: &Arc<Self>) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let waiting: Vec<(String, String)> = self.mail.lock().unwrap().ledger.iter().filter(|(_, e)| e.state == "waiting").map(|(k, e)| (k.clone(), e.chat.clone())).collect();
        // Mail waiting on a chat another app holds: one look at what runs elsewhere for the round.
        let held_elsewhere = { let r = self.mail.lock().unwrap(); waiting.iter().any(|(k, _)| r.ledger.get(k).is_some_and(|e| e.why.starts_with("open in"))) };
        if held_elsewhere {
            self.mark_elsewhere().await;
        }
        for (key, chat) in waiting {
            let sid = SessionId::new(chat.clone());
            let ready = {
                let archived = self.sessions.read().await.iter().find(|e| e.session_id == sid).map(|e| e.archived_at.is_some());
                match archived {
                    None => false,
                    Some(true) => false,
                    Some(false) => {
                        let elsewhere = self.sessions.read().await.iter().any(|e| e.session_id == sid && e.elsewhere.is_some());
                        let was_elsewhere = self.mail.lock().unwrap().ledger.get(&key).is_some_and(|e| e.why.starts_with("open in"));
                        !elsewhere && (self.connections.read().await.contains_key(&sid) || self.project_open(&chat).await || was_elsewhere)
                    }
                }
            };
            // A chat whose start failed is not tried again by the round before its backoff is over.
            if !ready || !self.start_due(&chat) {
                continue;
            }
            let _one = self.mail_lock.lock().await;
            // Re-check ledger entry after acquiring `mail_lock` to eliminate stale-snapshot double delivery.
            let still_waiting = {
                let r = self.mail.lock().unwrap();
                let entry_ok = r
                    .ledger
                    .get(&key)
                    .is_some_and(|e| e.state == "waiting" && e.chat == chat);
                let paused = self.flag_on(wire::devflags::ROLL_AGENT_PREVIEW)
                    && r.of_chat(&chat).is_some_and(|m| m.paused);
                entry_ok && !paused
            };
            if !still_waiting {
                continue;
            }
            let Some(meta) = self.mail_meta_of(&folder, &key) else {
                self.mail.lock().unwrap().set(&key, "done", &chat, "");
                self.mail_changed();
                continue;
            };
            self.mail_deliver(&key, &chat, meta).await;
        }
    }

    /// A message's card, read again from its file.
    fn mail_meta_of(&self, folder: &Path, key: &str) -> Option<MailMeta> {
        let path = folder.join(key);
        let (header, words) = mail::read_message_in(folder, key)?;
        let name = key.strip_prefix("to-")?.split('/').next()?.to_owned();
        let file = key.rsplit('/').next()?.to_owned();
        let sender = self.mail.lock().unwrap().holder(&header.from).cloned();
        let names = self.project_names();
        let project = sender.as_ref().and_then(|s| self.projects_of(&s.chat).first().cloned()).and_then(|t| names.iter().find(|(i, _)| *i == t).map(|(_, n)| n.clone()));
        Some(MailMeta { mailbox: name, file, path: path.display().to_string(), header, words, project, sender_chat: sender.map(|s| s.chat) })
    }

    /// The key of a queued mail.
    pub(super) fn mail_key(m: &MailMeta) -> String {
        format!("to-{}/{}", m.mailbox, m.file)
    }

    /// A chat's turn ended: the mail it had is filed in `done/` (what still waits in its queue is not).
    pub(super) fn mail_turn_ended(&self, chat: &str) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let queued: Vec<String> = self.queues.lock().unwrap().get(chat).map(|v| v.iter().filter_map(|m| m.mail.as_ref().map(Self::mail_key)).collect()).unwrap_or_default();
        let sent: Vec<String> = self.mail.lock().unwrap().ledger.iter().filter(|(k, e)| e.state == "sent" && e.chat == chat && !queued.contains(k)).map(|(k, _)| k.clone()).collect();
        if sent.is_empty() {
            return;
        }
        for k in sent {
            mail::file_done(&folder, &k);
            self.mail.lock().unwrap().set(&k, "done", chat, "");
            eprintln!("mail: {k} filed in done/");
        }
        self.mail_changed();
    }

    /// The ledger's state for a queued mail, when it is sent or put back.
    pub(super) fn mail_mark(&self, m: &MailMeta, chat: &str, state: &str) {
        if !self.mail_cfg.delivers {
            return;
        }
        self.mail.lock().unwrap().set(&Self::mail_key(m), state, chat, "");
        self.mail_changed();
    }

    /// A queued mail dropped from its chat's queue: filed, never delivered.
    pub(super) fn mail_dropped(&self, m: &MailMeta, chat: &str) {
        let Some(folder) = self.mail_folder_rw().map(Path::to_path_buf) else { return };
        let k = Self::mail_key(m);
        mail::file_done(&folder, &k);
        self.mail.lock().unwrap().set(&k, "done", chat, "");
        self.mail_changed();
    }

    // ---- the mail view's asks ----

    /// One ask of the mail. `rendered`: from a page the Editor rendered; the gate's
    /// answers are taken only from one.
    pub(super) async fn mail_op(self: &Arc<Self>, op: MailOp, rendered: bool) -> Result<serde_json::Value, String> {
        let gate = matches!(
            op,
            MailOp::Create { .. }
                | MailOp::Grant { .. }
                | MailOp::TakeBack { .. }
                | MailOp::Deliver { .. }
                | MailOp::Refuse { .. }
                | MailOp::Dismiss { .. }
        );
        if gate && !rendered {
            eprintln!("mail: a gate answer from a connection that did not load the page, refused");
            return Err("not taken: only a click in the Editor's mail view answers this".into());
        }
        match op {
            MailOp::Create { session_id, name } => self.mail_create(&session_id, name.trim()).await.map(|_| serde_json::json!({})),
            MailOp::Rename { session_id, name } => self.mail_rename(&session_id, name.trim()).await.map(|_| serde_json::json!({})),
            MailOp::List { session_id } => Ok(serde_json::to_value(self.mail_list(&session_id)).unwrap_or_default()),
            MailOp::Read { path } => {
                let rel_path = Path::new(&path)
                    .strip_prefix(&self.mail_cfg.folder)
                    .ok()
                    .and_then(|p| p.to_str())
                    .ok_or_else(|| "not a message in the mailbox folder".to_owned())?;
                let text = mail::read_text_beneath(&self.mail_cfg.folder, rel_path)
                    .ok_or_else(|| "that message is not there any more".to_owned())?;
                Ok(serde_json::json!({ "text": text }))
            }
            MailOp::Dismiss { key } => {
                if !self.mail.lock().unwrap().dismiss_no_sender(&key) {
                    return Err("that mail is no longer listed".into());
                }
                eprintln!("mail: {key} dismissed by the owner (nobody to return it to)");
                self.mail_changed();
                Ok(serde_json::json!({}))
            }
            MailOp::Deliver { held_id } => self.held_decide(&held_id, "delivered").await,
            MailOp::Refuse { held_id } => self.held_decide(&held_id, "refused").await,
            MailOp::Grant { held_id: Some(h), .. } => {
                let (sender_project, chat) = {
                    let r = self.mail.lock().unwrap();
                    let held = r.held.iter().find(|x| x.id == h && x.decision.is_empty()).cloned().ok_or("that message is no longer held")?;
                    let (p, _) = self.held_why(&r, &held, &self.project_names());
                    (p, held.chat)
                };
                let theirs = sender_project.ok_or("its sender has no project to grant")?;
                let mine = self.projects_of(&chat).first().cloned().ok_or("this chat is in no project")?;
                self.grant(&theirs, &mine);
                self.held_decide(&h, "granted").await?;
                self.held_recheck().await;
                Ok(serde_json::json!({}))
            }
            MailOp::Grant { session_id: Some(s), project: Some(p), .. } => {
                let mine = self.projects_of(&s).first().cloned().ok_or("this chat is in no project")?;
                if mine == p {
                    return Err("a chat's own project hears it already".into());
                }
                self.grant(&p, &mine);
                self.held_recheck().await;
                Ok(serde_json::json!({}))
            }
            MailOp::Grant { .. } => Err("a grant names a held message, or a chat and a project".into()),
            MailOp::TakeBack { grant_id } => {
                let found = {
                    let mut r = self.mail.lock().unwrap();
                    let n = r.grants.len();
                    r.grants.retain(|g| g.id != grant_id);
                    let found = n != r.grants.len();
                    if found {
                        r.remove_grant_file(&grant_id);
                    }
                    found
                };
                if !found {
                    return Err("no such grant".into());
                }
                eprintln!("mail: grant {grant_id} taken back by the owner");
                self.mail_changed();
                Ok(serde_json::json!({}))
            }
        }
    }

    fn grant(&self, x: &str, y: &str) {
        let names = self.project_names();
        let name = |id: &str| names.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone()).unwrap_or_default();
        let id = mail::grant_id(x, y);
        let (a, b) = if x <= y { (x, y) } else { (y, x) };
        let g = Grant { id: id.clone(), a: a.into(), b: b.into(), a_name: name(a), b_name: name(b), at: crate::now_rfc3339(), by: "the owner, by a click in the mail view".into() };
        let mut r = self.mail.lock().unwrap();
        if !r.grants.iter().any(|x| x.id == id) {
            r.save_grant(&g);
            r.grants.push(g);
            eprintln!("mail: grant {id} made by the owner");
        }
    }

    /// The owner's answer to one held message: `delivered` / `granted` (it goes in), `refused` (a short
    /// mail back to the sender; filed).
    async fn held_decide(self: &Arc<Self>, id: &str, decision: &str) -> Result<serde_json::Value, String> {
        let held = {
            let mut r = self.mail.lock().unwrap();
            let h = r.held.iter_mut().find(|x| x.id == id && x.decision.is_empty()).ok_or("that message is no longer held")?;
            h.decision = decision.into();
            h.decided_at = crate::now_rfc3339();
            let h = h.clone();
            r.save_held(&h);
            h
        };
        if decision.starts_with("delivered: gate off") {
            eprintln!("mail: {} {decision}", held.key);
        } else {
            eprintln!("mail: {} {decision} by the owner", held.key);
        }
        let folder = self.mail_cfg.folder.clone();
        if decision == "refused" {
            if let Some(f) = self.mail_folder_rw().map(Path::to_path_buf) {
                let receiver = self.mail.lock().unwrap().of_chat(&held.chat).map(|m| m.name.clone()).unwrap_or(held.mailbox.clone());
                let file = held.key.rsplit('/').next().unwrap_or(&held.key).to_owned();
                if !held.from.is_empty() && wire::mail::valid_name(&held.from) {
                    // The notice passes the gate (marked first, so the watcher knows it).
                    let stamp = mail::stamp_now();
                    let guess = format!("to-{}/{stamp}-{receiver}-refused.md", held.from);
                    self.mail.lock().unwrap().set(&guess, "notice", "", "");
                    if let Some(k) = mail::write_refusal(&f, &held.from, &receiver, &file) {
                        if k != guess {
                            let mut r = self.mail.lock().unwrap();
                            r.ledger.remove(&guess);
                            r.rev += 1;
                            r.set(&k, "notice", "", "");
                        }
                        let p = f.join(&k);
                        let me = self.clone();
                        tokio::spawn(async move { me.mail_arrived(p).await });
                    }
                }
                mail::file_done(&f, &held.key);
                self.mail.lock().unwrap().set(&held.key, "refused", &held.chat, "");
            }
            self.mail_changed();
            return Ok(serde_json::json!({}));
        }
        let Some(meta) = self.mail_meta_of(&folder, &held.key) else {
            self.mail_changed();
            return Err("its file is not there any more".into());
        };
        {
            let mut r = self.mail.lock().unwrap();
            r.ledger.remove(&held.key);
            r.rev += 1;
        }
        self.mail_changed();
        let _one = self.mail_lock.lock().await;
        self.mail_deliver(&held.key, &held.chat, meta).await;
        Ok(serde_json::json!({}))
    }

    /// At start and after a grant: held messages the gate now lets through go in. In 0.1 the gate lets
    /// everything through, so every undecided held message is delivered and marked so.
    async fn held_recheck(self: &Arc<Self>) {
        let open: Vec<Held> = self.mail.lock().unwrap().held.iter().filter(|h| h.decision.is_empty()).cloned().collect();
        for h in open {
            let sender = self.mail.lock().unwrap().holder(&h.from).cloned();
            let theirs = sender.map(|s| self.projects_of(&s.chat)).unwrap_or_default();
            let mine = self.projects_of(&h.chat);
            if mail::may_hear(&theirs, &mine, &self.mail.lock().unwrap()) {
                let _ = self.held_decide(&h.id, "delivered: gate off in 0.1").await;
            }
        }
        self.mail_changed();
    }

    async fn chat_name(&self, chat: &str) -> String {
        self.sessions.read().await.iter().find(|e| e.session_id.0.as_ref() == chat).map(|e| e.shown_name()).unwrap_or_else(|| "another chat".into())
    }

    /// Who holds `name` other than `chat`, by its shown name.
    async fn taken_by(&self, name: &str, chat: &str) -> Option<String> {
        let other = self.mail.lock().unwrap().holder(name).filter(|m| m.chat != chat).map(|m| m.chat.clone())?;
        Some(self.chat_name(&other).await)
    }

    async fn mail_create(self: &Arc<Self>, chat: &str, name: &str) -> Result<(), String> {
        if !wire::mail::valid_name(name) {
            return Err("a mailbox's name is lower-case letters, digits and -, up to 40".into());
        }
        if !self.sessions.read().await.iter().any(|e| e.session_id.0.as_ref() == chat) {
            return Err("no such chat".into());
        }
        if self.mail.lock().unwrap().of_chat(chat).is_some() {
            return Err("this chat has a mailbox already".into());
        }
        if let Some(who) = self.taken_by(name, chat).await {
            return Err(format!("\u{201c}{name}\u{201d} is held by \u{201c}{who}\u{201d}"));
        }
        let shown = self.chat_name(chat).await;
        let m = Mailbox {
            name: name.into(),
            chat: chat.into(),
            aliases: vec![],
            since: crate::now_rfc3339(),
            since_ms: crate::workspace::now_ms(),
            alias_since_ms: std::collections::BTreeMap::new(),
            alias_origin_folder: std::collections::BTreeMap::new(),
            owner_agent_id: None,
            paused: false,
        };
        {
            let mut r = self.mail.lock().unwrap();
            r.save_mailbox(&m);
            r.mailboxes.push(m);
        }
        if let Some(f) = self.mail_folder_rw() {
            let _ = std::fs::create_dir_all(f.join(format!("to-{name}")));
            mail::readme_add(f, name, &shown);
        }
        eprintln!("mail: {chat} holds the mailbox {name}");
        self.mail_changed();
        Ok(())
    }

    async fn mail_rename(self: &Arc<Self>, chat: &str, name: &str) -> Result<(), String> {
        if !wire::mail::valid_name(name) {
            return Err("a mailbox's name is lower-case letters, digits and -, up to 40".into());
        }
        if let Some(who) = self.taken_by(name, chat).await {
            return Err(format!("\u{201c}{name}\u{201d} is held by \u{201c}{who}\u{201d}"));
        }
        let (mut shown, origin_folder) = {
            let list = self.sessions.read().await;
            let sess = list.iter().find(|e| e.session_id.0.as_ref() == chat);
            let shown = sess
                .map(|e| e.shown_name())
                .unwrap_or_else(|| "another chat".into());
            let folder = sess.map(|e| crate::features::roll_adapter::canonical_folder_str(&e.folder.path));
            (shown, folder)
        };
        let old = {
            let _mail_gate = self.mail_lock.lock().await;
            let mut r = self.mail.lock().unwrap();
            if r.holder(name).is_some_and(|m| m.chat != chat) {
                return Err(format!("\u{201c}{name}\u{201d} is already held by another chat"));
            }
            let i = r.mailboxes.iter().position(|m| m.chat == chat).ok_or("this chat has no mailbox")?;
            let old = r.mailboxes[i].name.clone();
            if old == name {
                return Ok(());
            }
            if let Some(ref aid) = r.mailboxes[i].owner_agent_id {
                if let Some(aname) = crate::features::roll_adapter::owner_agent_name(&self.state_dir, aid) {
                    shown = aname;
                }
            }
            let prev = r.mailboxes[i].rename_to(name, None, origin_folder.as_deref());
            let m = r.mailboxes[i].clone();
            // Write new canonical mailbox record BEFORE removing the old file (crash-safe order).
            r.save_mailbox(&m);
            r.remove_mailbox_file(&prev);
            prev
        };
        if let Some(f) = self.mail_folder_rw() {
            let _ = std::fs::create_dir_all(f.join(format!("to-{name}")));
            mail::readme_rename(f, &old, name, &shown);
        }
        eprintln!("mail: the mailbox {old} is now {name}");
        self.mail_changed();
        Ok(())
    }

    /// The mail view's In and Out for a chat's mailbox: read from the folder, never written.
    fn mail_list(&self, chat: &str) -> MailList {
        let r = self.mail.lock().unwrap();
        let Some(m) = r.of_chat(chat) else { return MailList::default() };
        let names: Vec<String> = std::iter::once(m.name.clone()).chain(m.aliases.clone()).collect();
        let folder = &self.mail_cfg.folder;
        let first = |w: &str| w.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(160).collect::<String>();
        let at = |file: &str, p: &Path| {
            wire::mail::file_time(file)
                .map(|(y, mo, d, h, mi)| crate::mail::civil_ms(y, mo, d, h, mi))
                .unwrap_or_else(|| mail::message_ms(p))
        };
        let mut inbox = vec![];
        let mut outbox = vec![];
        let mut seen = std::collections::HashSet::new();
        let mut look = |dir: &str, in_done: bool, inbox: &mut Vec<MailItem>, outbox: &mut Vec<MailItem>| {
            for (file, p) in mail::files(folder, dir) {
                let rel = format!("{dir}/{file}");
                let Some((h, w)) = mail::read_message_in(folder, &rel) else { continue };
                let to_me = dir.strip_prefix("to-").is_some_and(|n| names.iter().any(|x| x == n)) || (in_done && names.contains(&h.to));
                let from_me = names.contains(&h.from) && !to_me;
                if to_me && seen.insert(format!("in:{file}")) {
                    let key = if in_done { format!("to-{}/{file}", h.to) } else { format!("{dir}/{file}") };
                    let e = r.ledger.get(&key).or_else(|| names.iter().find_map(|n| r.ledger.get(&format!("to-{n}/{file}"))));
                    inbox.push(MailItem { file: file.clone(), path: p.display().to_string(), who: h.from.clone(), kind: h.kind.clone(), at: at(&file, &p), first_line: first(&w), status: status_words(e, in_done) });
                } else if from_me && seen.insert(format!("out:{file}")) {
                    outbox.push(MailItem { file: file.clone(), path: p.display().to_string(), who: h.to.clone(), kind: h.kind.clone(), at: at(&file, &p), first_line: first(&w), status: if in_done { "read".into() } else { "waiting".into() } });
                }
            }
        };
        for b in mail::boxes(folder) {
            look(&format!("to-{b}"), false, &mut inbox, &mut outbox);
        }
        look("done", true, &mut inbox, &mut outbox);
        // An answer to one's own: "answered" on In, "a reply came" on Out.
        let ins: Vec<(String, String)> = inbox.iter().map(|i| (i.file.clone(), i.path.clone())).collect();
        let res = |path: &str| {
            Path::new(path)
                .strip_prefix(folder)
                .ok()
                .and_then(|p| p.to_str())
                .and_then(|rel| mail::read_message_in(folder, rel))
                .map(|(h, _)| h.re)
                .unwrap_or_default()
        };
        let in_res: Vec<String> = ins.iter().map(|(_, p)| res(p)).collect();
        let out_res: Vec<String> = outbox.iter().map(|o| res(&o.path)).collect();
        for o in outbox.iter_mut() {
            if in_res.iter().any(|r| *r == o.file) {
                o.status = "a reply came".into();
            }
        }
        for i in inbox.iter_mut() {
            if i.status == "read" && out_res.iter().any(|r| *r == i.file) {
                i.status = "answered".into();
            }
        }
        inbox.sort_by(|a, b| b.at.cmp(&a.at));
        outbox.sort_by(|a, b| b.at.cmp(&a.at));
        MailList { inbox, outbox }
    }
}

/// Pure host mail openness check:
/// - Flag OFF: legacy rule (matches project tab, or `project: None` tab when `mine.is_empty()`).
/// - Flag ON (`project_first == true`): ignores dormant `project: None` tabs on disk. For a chat
///   with `mine.is_empty()`, counts open if any holding project (via `places`, including worktree
///   main repo) has an open tab in an open window, or — for truly folder-unheld unassigned chats —
///   whenever any Editor window is open.
pub(crate) fn is_project_open(
    store: &crate::workspace::Store,
    open_windows: &[String],
    chat: &str,
    chat_places: &[String],
    project_first: bool,
) -> bool {
    let mine: Vec<&str> = store
        .projects
        .iter()
        .filter(|p| p.has(chat))
        .map(|p| p.id.as_str())
        .collect();
    if !project_first {
        return store
            .windows
            .iter()
            .filter(|(id, _)| open_windows.contains(id))
            .map(|(_, win)| win)
            .any(|win| {
                win.tabs.iter().any(|t| match &t.project {
                    Some(p) => mine.contains(&p.as_str()),
                    None => mine.is_empty(),
                })
            });
    }

    let has_open_tab_for = |targets: &[&str]| -> bool {
        store
            .windows
            .iter()
            .filter(|(id, _)| open_windows.contains(id))
            .map(|(_, win)| win)
            .any(|win| {
                win.tabs
                    .iter()
                    .any(|t| t.project.as_deref().is_some_and(|p| targets.contains(&p)))
            })
    };

    if !mine.is_empty() {
        return has_open_tab_for(&mine);
    }

    let holding: Vec<&str> = store
        .projects
        .iter()
        .filter(|p| {
            chat_places.iter().any(|f| {
                !f.is_empty()
                    && (p.holds(f)
                        || wire::safeshare::copy_root(f).is_some_and(|r| p.holds(r)))
            })
        })
        .map(|p| p.id.as_str())
        .collect();
    if !holding.is_empty() {
        has_open_tab_for(&holding)
    } else {
        !open_windows.is_empty()
    }
}

#[cfg(test)]
mod mailserve_tests {
    use super::*;
    use crate::workspace::{Store, WindowEntry};
    use wire::{Layout, Project, WorkspaceTab};

    fn mk_tab(id: &str, project: Option<&str>) -> WorkspaceTab {
        WorkspaceTab {
            id: id.into(),
            project: project.map(str::to_owned),
            layout: Layout::Pane { id: "p".into(), session: None, widget: None, locked: false },
            focused: "p".into(),
            floats: vec![],
        }
    }

    #[test]
    fn project_open_ignores_dormant_everything_and_checks_holding_or_unheld_fallback() {
        let mut store = Store::default();
        store.projects.push(Project {
            id: "proj-a".into(),
            name: "A".into(),
            folders: vec!["/repo/a".into()],
            chats: vec!["c-in-a".into()],
            ..Default::default()
        });
        store.projects.push(Project {
            id: "proj-b".into(),
            name: "B".into(),
            folders: vec!["/repo/b".into()],
            chats: vec![],
            ..Default::default()
        });
        // Window w1 has a dormant on-disk `everything` tab plus `proj-b` open (NOT `proj-a`).
        store.windows.insert(
            "w1".into(),
            WindowEntry {
                tabs: vec![mk_tab("everything", None), mk_tab("t-b", Some("proj-b"))],
                active: "t-b".into(),
                used: 1,
                seen: 1,
                safe_share: false,
            },
        );
        let open = vec!["w1".to_owned()];

        // Assigned chat in proj-a is closed (only proj-b tab is open).
        assert!(!is_project_open(&store, &open, "c-in-a", &["/repo/a".into()], true));

        // Unassigned chat in /repo/a (held by proj-a) or worktree of /repo/a:
        // dormant `everything` tab is IGNORED -> closed because proj-a tab is not open.
        assert!(!is_project_open(&store, &open, "c-unassigned-a", &["/repo/a/sub".into()], true));
        assert!(!is_project_open(&store, &open, "c-wt-a", &["/tmp/wt".into(), "/repo/a".into()], true));
        // Whereas Flag-OFF would have matched the `everything` tab!
        assert!(is_project_open(&store, &open, "c-unassigned-a", &["/repo/a/sub".into()], false));

        // Unassigned chat in /repo/b (or worktree of /repo/b): proj-b IS open -> counts open!
        assert!(is_project_open(&store, &open, "c-unassigned-b", &["/repo/b".into()], true));
        assert!(is_project_open(&store, &open, "c-wt-b", &["/repo/b-worktrees/fix".into()], true));

        // Truly folder-unheld unassigned chat (e.g., ancestor folder or post-Default deletion):
        // counts open whenever any Editor window is open, and closed when zero windows are open.
        assert!(is_project_open(&store, &open, "c-unheld", &["/repo".into()], true));
        assert!(!is_project_open(&store, &[], "c-unheld", &["/repo".into()], true));
    }

    #[tokio::test]
    async fn mail_create_is_refused_from_unrendered_connections() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-mailserve-create-gate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let state_dir = base.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let cfg = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: crate::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: false,
                why_not: Some("test".into()),
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::default(),
        };
        let host = HostState::new(&cfg);

        let err = host
            .mail_op(MailOp::Create { session_id: "s-test".into(), name: "probe".into() }, false)
            .await
            .unwrap_err();
        assert!(err.contains("not taken"), "expected rendered-page refusal, got: {err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn mail_rename_flag_off_preserves_watermarks_origin_and_writes_new_before_old_removal() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-mailserve-rename-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = base.join("state");
        let work_dir = base.join("work/alpha");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        let cfg = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: crate::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir: state_dir.clone(),
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: base.join("mail"),
                folder_from: "test".into(),
                delivers: true,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        let host = HostState::new(&cfg);
        let sess: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s-ren",
            "agent": "codex",
            "kind": "codex",
            "folder": crate::folder(&work_dir),
            "title": "Rename Chat",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap();
        host.sessions.write().await.push(sess);

        host.mail_create("s-ren", "first-box").await.unwrap();
        let orig_wm = host.mail.lock().unwrap().holder("first-box").unwrap().since_ms;
        host.mail_rename("s-ren", "second-box").await.unwrap();

        let r = host.mail.lock().unwrap();
        let mb = r.holder("second-box").expect("renamed mailbox");
        assert_eq!(mb.name, "second-box");
        assert_eq!(mb.aliases, vec!["first-box"]);
        assert_eq!(mb.watermark_for("first-box"), orig_wm);
        assert!(
            mb.alias_origin_folder
                .get("first-box")
                .is_some_and(|p| p.ends_with("work/alpha")),
            "mail_rename must record alias_origin_folder even with feature flags OFF"
        );
        assert!(state_dir.join("mailboxes/second-box.toml").exists());
        assert!(!state_dir.join("mailboxes/first-box.toml").exists());
        drop(r);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn mail_retry_waiting_rechecks_ledger_after_acquiring_mail_lock() {
        let base = std::env::temp_dir().join(format!(
            "pioneer-mailserve-retry-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let state_dir = base.join("state");
        let mail_dir = base.join("mail");
        let work_dir = base.join("work/proj");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(mail_dir.join("to-inbox")).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::write(
            mail_dir.join("to-inbox/peer-ping.md"),
            "from: sender\nto: inbox\ntype: request\nre: -\nneeds-reply: no\ntouches: -\n\nHello.\n",
        )
        .unwrap();

        let cfg = crate::server::HostConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: Vec::new(),
            config_home: base.clone(),
            allowed_hosts_override: false,
            page_dir: base.clone(),
            registry: crate::AgentRegistry::default(),
            recent_folders: Vec::new(),
            recent_file: None,
            state_dir,
            checkout: PathBuf::new(),
            memory: false,
            memory_store: crate::memory::Memory::starting(None),
            root: base.clone(),
            mail: crate::mail::MailConfig {
                folder: mail_dir,
                folder_from: "test".into(),
                delivers: true,
                why_not: None,
            },
            service_pool: crate::bootstrap::DEFAULT_SERVICE_PORTS,
            service_shared: base.join("services"),
            labs_dir: None,
            native_ws_token: false,
            stack: crate::bootstrap::StackConfig::default(),
            dictation: crate::bootstrap::DictationConfig::default(),
            dev: false,
            dev_flags: wire::DevFlags::none(),
        };
        let host = HostState::new(&cfg);
        let sess: wire::SessionEntry = serde_json::from_value(serde_json::json!({
            "session_id": "s-wait",
            "agent": "codex",
            "kind": "codex",
            "folder": crate::folder(&work_dir),
            "title": "Waiting Chat",
            "state": wire::SessionState::Idle,
            "updated_at": crate::now_rfc3339(),
        }))
        .unwrap();
        host.sessions.write().await.push(sess);
        host.open_windows.lock().unwrap().insert("w1".into(), 1);
        host.workspace.lock().unwrap().store.windows.insert(
            "w1".into(),
            crate::workspace::WindowEntry {
                tabs: vec![mk_tab("everything", None)],
                active: "everything".into(),
                used: 1,
                seen: 1,
                safe_share: false,
            },
        );
        host.mail
            .lock()
            .unwrap()
            .set("to-inbox/peer-ping.md", "waiting", "s-wait", "project not open");

        // Hold `mail_lock` while `mail_retry_waiting` starts, transition ledger to `"done"`,
        // then release `mail_lock` -> `mail_retry_waiting` MUST re-check and NOT re-queue!
        let gate = host.mail_lock.lock().await;
        let h2 = host.clone();
        let retry_task = tokio::spawn(async move {
            h2.mail_retry_waiting().await;
        });
        tokio::task::yield_now().await;
        host.mail
            .lock()
            .unwrap()
            .set("to-inbox/peer-ping.md", "done", "s-wait", "");
        drop(gate);
        retry_task.await.unwrap();

        assert_eq!(
            host.mail.lock().unwrap().state_of("to-inbox/peer-ping.md"),
            Some("done"),
            "mail_retry_waiting must re-check ledger under mail_lock and never double-deliver"
        );
        assert!(
            host.queues.lock().unwrap().get("s-wait").is_none_or(|q| q.is_empty()),
            "no duplicate mail may be queued after ledger transitioned to done"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
