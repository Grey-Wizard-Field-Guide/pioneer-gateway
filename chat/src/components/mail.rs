//! Mail run by the Gateway Service: the mail button beside the pane's lock, the
//! dialog that gives a chat its mailbox, the mail view (rename, In, Out; Held and Talks with hidden in 0.1) and the mail
//! card in the thread. Grants, deliveries and refusals go to the Gateway Service only from a real click
//! (a script's `.click()` in the page is not taken; the Gateway Service also refuses them from a socket
//! that did not load the page).

use std::collections::HashSet;
use std::rc::Rc;

use dioxus::prelude::*;
use serde_json::Value;
use wire::mail::{MailItem, MailList, MailMeta, MailOp, MailState};

use super::PaneCtx;

/// What every pane shares about mail.
#[derive(Clone, Copy)]
pub struct MailCtx {
    pub state: ReadSignal<MailState>,
    /// The panes whose mail view is out.
    pub views: Signal<HashSet<String>>,
}

/// Asks the Gateway Service one thing of the mail; the answer comes back on the receiver.
#[derive(Clone)]
pub struct MailCall(pub Rc<dyn Fn(MailOp) -> futures::channel::oneshot::Receiver<Result<Value, String>>>);

async fn ask(op: MailOp) -> Result<Value, String> {
    let Some(call) = try_consume_context::<MailCall>() else { return Err("not connected".into()) };
    (call.0)(op).await.unwrap_or_else(|_| Err("no answer".into()))
}

/// A real click by the person (not one a script made in the page).
fn real(e: &Event<MouseData>) -> bool {
    e.data().downcast::<web_sys::MouseEvent>().map(|m| m.is_trusted()).unwrap_or(false)
}

/// The envelope, drawn like the lock (stroke 1.5, round).
#[component]
pub fn Envelope(#[props(default = 13)] size: u32) -> Element {
    let s = size.to_string();
    rsx! {
        svg { class: "shrink-0", width: "{s}", height: "{s}", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
            rect { x: "2", y: "3.5", width: "12", height: "9", rx: "1.6" }
            path { d: "M2.6 4.4 8 8.6l5.4-4.2" }
        }
    }
}

/// A chat's projects (names), from the shared projects.
fn projects_of(ctx: &PaneCtx, chat: &str) -> Vec<(String, String)> {
    // Safe-Share: a private project is absent from the mail view of a window that is on.
    ctx.ws.read().projects.iter().filter(|p| p.has(chat) && !crate::safeshare::project_absent(Some(&p.id))).map(|p| (p.id.clone(), p.name.clone())).collect()
}

fn project_name(ctx: &PaneCtx, id: &str) -> String {
    ctx.ws.read().projects.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "a project no longer here".into())
}

/// When a message was written: "18:40" today, else "" (its file's time, as written).
fn when(at: u64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(at as f64));
    let now = js_sys::Date::new_0();
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if d.get_utc_full_year() == now.get_full_year() && d.get_utc_month() == now.get_month() && d.get_utc_date() == now.get_date() {
        format!("{:02}:{:02}", d.get_utc_hours(), d.get_utc_minutes())
    } else {
        format!("{} {}", d.get_utc_date(), M[d.get_utc_month() as usize % 12])
    }
}

/// Whether the page shows held mail and grants: the Held and Talks with tabs, the amber held count. Off
/// in 0.1: every agent can mail every other and nothing is held; 0.2 brings the
/// barriers back, rebuilt on Matrix.
const GATE_SHOWN: bool = false;

/// The mail button, just left of the pane's lock: the envelope alone (dim) when the chat has no mailbox;
/// else its name and a blue count for mail waiting to go in (an amber count for held mail when the gate
/// is shown, not in 0.1).
///
/// `bare` (item 75, a narrow pane's header): the envelope and its counts without the mailbox's name, which shows on
/// hover (the button's tooltip names it).
#[component]
pub fn MailButton(pane: String, session: String, #[props(default)] bare: bool) -> Element {
    let mail = use_context::<MailCtx>();
    let mut views = mail.views;
    let mut dialog = use_signal(|| false);
    let info = mail.state.read().of_chat(&session).cloned();
    let open = views.read().contains(&pane);
    let p = pane.clone();
    // The dialog belongs to the button whatever it shows next: Create mailbox closes it after the
    // button has already turned into the mailbox's name.
    let button = match info {
        None => rsx! {
            button { class: "mail-btn shrink-0 size-7 grid place-items-center rounded-[7px] border border-line2 bg-card text-faint cursor-pointer hover:text-fg-dim",
                "data-state": "none",
                title: "Give this chat a mailbox",
                onclick: move |e: MouseEvent| { e.stop_propagation(); dialog.set(true) },
                Envelope {}
            }
        },
        Some(m) => rsx! {
            button { class: if open { "mail-btn shrink-0 h-7 inline-flex items-center gap-1.5 pl-2 pr-1.5 rounded-[7px] border border-blue bg-blue/15 text-fg cursor-pointer" } else { "mail-btn shrink-0 h-7 inline-flex items-center gap-1.5 pl-2 pr-1.5 rounded-[7px] border border-line2 bg-card text-fg cursor-pointer hover:border-blue/60" },
                "data-state": if open { "open" } else { "has" },
                "data-name": "{m.name}",
                title: if GATE_SHOWN { "The mailbox {m.name}: rename it, read its mail, what is held for you, who it talks with" } else { "The mailbox {m.name}: rename it, read its mail" },
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    let mut v = views.write();
                    if !v.remove(&p) {
                        v.insert(p.clone());
                    }
                },
                span { class: "text-cyan flex", Envelope {} }
                if !bare {
                    span { class: "font-mono text-[11.5px] max-w-[140px] truncate pr-0.5", "{m.name}" }
                }
                if m.waiting > 0 {
                    span { class: "mail-count-waiting min-w-[16px] h-4 px-1 grid place-items-center rounded-full bg-blue text-bg text-[10px] font-bold", title: "{m.waiting} waiting to go in", "{m.waiting}" }
                }
                if GATE_SHOWN && m.held > 0 {
                    span { class: "mail-count-held min-w-[16px] h-4 px-1 grid place-items-center rounded-full bg-yellow text-bg text-[10px] font-bold", title: "{m.held} held for you", "{m.held}" }
                }
            }
        },
    };
    // The dialog sits after the button in both of its looks, so it lives through the button's change
    // (its Create answer comes after the mailbox already shows).
    rsx! {
        {button}
        if dialog() {
            MailboxDialog { session: session.clone(), on_close: move |_| dialog.set(false) }
        }
    }
}

/// Whether a chat has a mailbox (its mail button shows its name).
pub fn has_mailbox(session: &str) -> bool {
    try_consume_context::<MailCtx>().is_some_and(|m| m.state.read().of_chat(session).is_some())
}

/// Mail waiting to go in to the chat (or held for the person, where held mail is shown): the blue dot on ⋯ while the
/// mail button is in it.
pub fn waiting(session: &str) -> bool {
    try_consume_context::<MailCtx>().and_then(|m| m.state.read().of_chat(session).map(|i| i.waiting > 0 || (GATE_SHOWN && i.held > 0))).unwrap_or(false)
}

/// The mail button as an entry of the pane's menu, when the header has no room for it: the mailbox's name
/// and its waiting count, opening the mail view; for a chat with none, "Give this chat a mailbox?".
pub fn header_entry(session: &str) -> super::MenuItem {
    use super::chat_actions::{HeaderAct, HeaderEntry};
    let info = try_consume_context::<MailCtx>().and_then(|m| m.state.read().of_chat(session).cloned());
    let entry = match info {
        Some(m) => HeaderEntry { detail: m.name.clone(), count: (m.waiting + if GATE_SHOWN { m.held } else { 0 }) as u32, note: String::new(), act: HeaderAct::MailView },
        None => HeaderEntry { detail: String::new(), count: 0, note: "give this chat a mailbox".into(), act: HeaderAct::MailNew },
    };
    super::MenuItem { label: "Mail", key: "", icon: "", intent: super::MenuAction::Header(entry) }
}

/// "Give this chat a mailbox?": the chat, its project, the name (filled from the chat's name), Create
/// mailbox or Not now. In the look of the Editor's New chat dialog.
#[component]
pub fn MailboxDialog(session: String, on_close: EventHandler<()>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let entry = ctx.sessions.read().sessions.iter().find(|e| e.session_id.0.as_ref() == session).cloned();
    let chat = entry.as_ref().map(|e| e.shown_name()).unwrap_or_default();
    let kind = entry.as_ref().map(|e| (e.kind, e.icon.clone(), e.agent.0.to_string()));
    let projects = projects_of(&ctx, &session);
    let project = if projects.is_empty() { "no project".to_owned() } else { projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>().join(", ") };
    let start = wire::mail::name_for(&chat);
    let mut name = use_signal(move || start);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let mut create = {
        let session = session.clone();
        move || {
            if busy() {
                return;
            }
            let n = name().trim().to_owned();
            if !wire::mail::valid_name(&n) {
                error.set(Some("A name is lower-case letters, digits and -, up to 40.".into()));
                return;
            }
            busy.set(true);
            let s = session.clone();
            spawn(async move {
                match ask(MailOp::Create { session_id: s, name: n }).await {
                    Ok(_) => on_close.call(()),
                    Err(e) => error.set(Some(e)),
                }
                busy.set(false);
            });
        }
    };
    let mut create2 = create.clone();
    rsx! {
        super::top_layer::TopLayer {
            div { class: "fixed inset-0 bg-bg/70 grid place-items-center z-40",
                onclick: move |e| { e.stop_propagation(); on_close.call(()) },
                onmousedown: move |e| e.stop_propagation(),
                div { "data-dialog": "mailbox", "data-display-unscaled": "yes", class: "mailbox-dialog w-[584px] max-w-[calc(100%-40px)] rounded-[14px] border border-line2 bg-panel shadow-[0_24px_60px_rgba(0,0,0,.55)] overflow-hidden cursor-default",
                    onclick: move |e| e.stop_propagation(),
                    onkeydown: move |e| if e.key() == Key::Escape { e.stop_propagation(); on_close.call(()) },
                    div { class: "h-[50px] flex items-center gap-2.5 px-[18px] border-b border-line",
                        span { class: "text-fg-strong font-semibold text-[15px]", "Give this chat a mailbox?" }
                        super::chat_actions::CloseX { on_close: move |_| on_close.call(()) }
                    }
                    div { class: "px-[18px] pt-4 pb-[18px] flex flex-col gap-3",
                        div { class: "flex items-center gap-2 min-w-0",
                            if let Some((k, ic, ag)) = kind { super::icon_picker::ChatMark { icon: ic, kind: k, size: 18, agent: ag } }
                            span { class: "mailbox-chat text-fg-strong text-[13.5px] truncate", "{chat}" }
                            span { class: "mailbox-project ml-auto shrink-0 text-muted text-[12px]", "{project}" }
                        }
                        div { class: "text-faint text-[10.5px] font-bold tracking-[.12em] uppercase mt-1", "Name" }
                        label { class: if error().is_some() { "h-10 flex items-center gap-2.5 px-3 rounded-[9px] border border-red/70 bg-bg" } else { "h-10 flex items-center gap-2.5 px-3 rounded-[9px] border border-blue/80 bg-bg" },
                            span { class: "text-cyan flex", Envelope { size: 15 } }
                            input { class: "mailbox-name flex-1 min-w-0 bg-transparent outline-none font-mono text-[13.5px] text-fg-strong",
                                value: "{name}", autofocus: true, spellcheck: "false",
                                onmounted: move |e| { let _ = e.data().set_focus(true); },
                                oninput: move |e| { name.set(e.value().to_ascii_lowercase()); error.set(None); },
                                onkeydown: move |e| if e.key() == Key::Enter { e.prevent_default(); create2() },
                            }
                        }
                        if let Some(err) = error() {
                            div { class: "mailbox-error text-red text-[12px]", "{err}" }
                        } else {
                            div { class: "text-faint text-[11.5px]", "Mail written to this name reaches this chat. A fork does not take it." }
                        }
                        div { class: "flex justify-end gap-2 mt-1",
                            button { class: "mailbox-notnow h-8 px-3.5 rounded-[8px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60",
                                onclick: move |_| on_close.call(()),
                                "Not now"
                            }
                            button { class: if busy() { "mailbox-create h-8 px-4 rounded-[8px] bg-blue text-bg font-semibold text-[12.5px] cursor-default opacity-60" } else { "mailbox-create h-8 px-4 rounded-[8px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer" },
                                onclick: move |_| create(),
                                "Create mailbox"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    In,
    Out,
    Held,
    Talks,
    /// Mail with nobody to return it to: shown while there is any.
    NoSender,
}

/// The mail view: out over the right of the pane, under its header; the thread stays where it was.
#[component]
pub fn MailView(pane: String, session: String) -> Element {
    let mail = use_context::<MailCtx>();
    let ctx = use_context::<PaneCtx>();
    let mut views = mail.views;
    let mut tab = use_signal(|| Tab::In);
    let mut list = use_signal(MailList::default);
    let mut renaming = use_signal(|| None::<String>);
    let mut rename_err = use_signal(|| None::<String>);
    let mut note = use_signal(|| None::<String>);
    // In and Out are read again whenever the mail changes.
    {
        let session = session.clone();
        use_effect(move || {
            let _ = mail.state.read();
            let s = session.clone();
            spawn(async move {
                if let Ok(v) = ask(MailOp::List { session_id: s }).await {
                    if let Ok(l) = serde_json::from_value::<MailList>(v) {
                        list.set(l);
                    }
                }
            });
        });
    }
    let state = mail.state.read().clone();
    let Some(me) = state.of_chat(&session).cloned() else { return rsx! {} };
    let held: Vec<wire::mail::HeldMail> = state.held.iter().filter(|h| h.session_id == session).cloned().collect();
    let mine = projects_of(&ctx, &session);
    let project = mine.first().map(|p| p.1.clone()).unwrap_or_else(|| "no project".into());
    let mut close = {
        let p = pane.clone();
        move || {
            views.write().remove(&p);
        }
    };
    let mut close2 = close.clone();
    let l = list.read().clone();
    let tab_btn = |t: Tab, id: &'static str, label: &'static str, n: usize, amber: bool| {
        let on = tab() == t;
        rsx! {
            button { class: if on { "mail-tab h-8 inline-flex items-center gap-2.5 px-3 rounded-[8px] border border-line2 bg-raised text-fg-strong font-semibold text-[12.5px] cursor-pointer" } else { "mail-tab h-8 inline-flex items-center gap-2.5 px-3 rounded-[8px] border border-transparent text-fg-dim text-[12.5px] cursor-pointer hover:text-fg" },
                "data-tab": id, "data-on": if on { "yes" } else { "no" },
                onclick: move |_| tab.set(t),
                "{label}"
                if id != "talks" {
                    span { class: if amber && n > 0 { "text-yellow font-semibold" } else { "text-faint" }, "{n}" }
                }
            }
        }
    };
    rsx! {
        div { class: "mail-view absolute top-[46px] right-0 bottom-0 z-20 w-[clamp(360px,52%,680px)] max-w-full flex flex-col bg-panel border-l border-line2 shadow-[-16px_0_40px_rgba(0,0,0,.35)]",
            "data-session": "{session}",
            tabindex: "-1",
            onmousedown: move |e| e.stop_propagation(),
            onkeydown: move |e| if e.key() == Key::Escape && renaming.peek().is_none() { e.stop_propagation(); close2() },
            div { class: "flex items-center gap-3 px-4 pt-3.5 pb-2",
                span { class: "text-cyan flex", Envelope { size: 15 } }
                match renaming() {
                    None => rsx! {
                        button { class: "mail-view-name shrink-0 max-w-[60%] whitespace-nowrap h-8 inline-flex items-center gap-2 pl-3 pr-2 rounded-[8px] border border-line2 bg-bg text-fg-strong font-mono font-semibold text-[13.5px] cursor-text hover:border-blue/60",
                            title: "Rename the mailbox: mail to its old name still reaches this chat",
                            onclick: { let n = me.name.clone(); move |_| { rename_err.set(None); renaming.set(Some(n.clone())) } },
                            "{me.name}"
                            svg { class: "text-muted", width: "12", height: "12", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                                path { d: "M10.5 2.5l3 3L6 13H3v-3z" }
                            }
                        }
                    },
                    Some(v) => rsx! {
                        input { class: "mail-rename-input h-8 w-[220px] px-3 rounded-[8px] border border-blue bg-bg text-fg-strong font-mono text-[13.5px] outline-none",
                            value: "{v}", spellcheck: "false",
                            onmounted: move |e| { let _ = e.data().set_focus(true); },
                            oninput: move |e| renaming.set(Some(e.value().to_ascii_lowercase())),
                            onkeydown: {
                                let s = session.clone();
                                move |e: KeyboardEvent| {
                                    if e.key() == Key::Escape {
                                        e.stop_propagation();
                                        renaming.set(None);
                                    } else if e.key() == Key::Enter {
                                        e.prevent_default();
                                        let n = renaming().unwrap_or_default().trim().to_owned();
                                        let s = s.clone();
                                        spawn(async move {
                                            match ask(MailOp::Rename { session_id: s, name: n }).await {
                                                Ok(_) => renaming.set(None),
                                                Err(e) => rename_err.set(Some(e)),
                                            }
                                        });
                                    }
                                }
                            },
                        }
                    },
                }
                span { class: "min-w-0 text-muted text-[12.5px] truncate", "{project}" }
                button { class: "mail-view-close ml-auto size-7 grid place-items-center rounded-[7px] text-muted text-[17px] leading-none cursor-pointer hover:text-fg hover:bg-raised",
                    title: "Close · Esc", "aria-label": "Close",
                    onclick: move |_| close(),
                    "×"
                }
            }
            if let Some(e) = rename_err() {
                div { class: "mail-rename-error px-4 pb-1 text-red text-[12px]", "{e}" }
            }
            if !me.aliases.is_empty() {
                div { class: "px-4 pb-1 text-faint text-[11.5px]", "also reached as {me.aliases.join(\", \")}" }
            }
            div { class: "flex items-center gap-1.5 px-4 pt-1 pb-3 border-b border-line",
                {tab_btn(Tab::In, "in", "In", l.inbox.len(), false)}
                {tab_btn(Tab::Out, "out", "Out", l.outbox.len(), false)}
                if GATE_SHOWN {
                    {tab_btn(Tab::Held, "held", "Held", held.len(), true)}
                    {tab_btn(Tab::Talks, "talks", "Talks with", 0, false)}
                }
                if !state.no_sender.is_empty() || tab() == Tab::NoSender {
                    {tab_btn(Tab::NoSender, "no-sender", "No sender", state.no_sender.len(), true)}
                }
            }
            if let Some(n) = note() {
                div { class: "mail-note px-4 pt-2 text-yellow text-[12px]", "{n}" }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto px-4 py-3",
                match tab() {
                    Tab::In => rsx! { MailRows { items: l.inbox.clone(), out: false } },
                    Tab::Out => rsx! { MailRows { items: l.outbox.clone(), out: true } },
                    Tab::Held => rsx! {
                        if held.is_empty() {
                            div { class: "text-faint text-[12.5px] py-6 text-center", "Nothing held for you." }
                        }
                        for h in held.iter() {
                            HeldCard { key: "{h.id}", item: h.clone(), on_note: move |n: Option<String>| note.set(n) }
                        }
                    },
                    Tab::Talks => rsx! { TalksWith { session: session.clone(), on_note: move |n: Option<String>| note.set(n) } },
                    Tab::NoSender => rsx! {
                        if state.no_sender.is_empty() {
                            div { class: "text-faint text-[12.5px] py-6 text-center", "No mail without a sender." }
                        } else {
                            div { class: "text-muted text-[12px] pb-3", "Mail whose sender names no mailbox: nobody to return it to or reply to. Every chat's mail view lists it until you dismiss it." }
                        }
                        for m in state.no_sender.iter() {
                            NoSenderCard { key: "{m.key}", item: m.clone(), on_note: move |n: Option<String>| note.set(n) }
                        }
                    },
                }
            }
            if !state.delivers {
                div { class: "mail-off px-4 py-2 border-t border-line text-faint text-[11.5px]", "This instance does not deliver mail: {state.why_not.clone().unwrap_or_default()}" }
            }
        }
    }
}

/// In or Out: each message's sender or receiver, type, time, first line and where it stands; a click
/// opens its whole text.
#[component]
fn MailRows(items: Vec<MailItem>, out: bool) -> Element {
    let mut open = use_signal(|| None::<(String, String)>);
    if items.is_empty() {
        return rsx! { div { class: "text-faint text-[12.5px] py-6 text-center", if out { "Nothing sent from this mailbox." } else { "No mail yet." } } };
    }
    rsx! {
        for it in items.iter() {
            {
                let path = it.path.clone();
                let shown = open().filter(|(p, _)| *p == it.path).map(|(_, t)| t);
                let pill = match it.status.as_str() {
                    "waiting for this turn" | "in this turn" | "a reply came" => "border-cyan/70 text-cyan",
                    "held for you" => "border-yellow/70 text-yellow",
                    s if s.starts_with("waiting") => "border-blue/60 text-blue",
                    _ => "border-line2 text-muted",
                };
                rsx! {
                    div { key: "{it.path}", class: "mail-row py-2.5 border-b border-raised cursor-pointer hover:bg-card/60 -mx-2 px-2 rounded-[6px]",
                        "data-file": "{it.file}", "data-status": "{it.status}",
                        title: "{it.path}",
                        onclick: move |_| {
                            if open.peek().as_ref().is_some_and(|(p, _)| *p == path) {
                                open.set(None);
                                return;
                            }
                            let p = path.clone();
                            spawn(async move {
                                let t = match ask(MailOp::Read { path: p.clone() }).await {
                                    Ok(v) => v.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_owned(),
                                    Err(e) => e,
                                };
                                open.set(Some((p, t)));
                            });
                        },
                        div { class: "flex items-center gap-2 min-w-0",
                            span { class: "text-faint text-[12px] w-3", if out { "→" } else { "←" } }
                            span { class: "text-fg-strong font-semibold text-[13px] truncate", "{it.who}" }
                            span { class: "text-muted text-[12px] truncate", "{it.kind}" }
                            span { class: "mail-status ml-auto shrink-0 h-5 px-2.5 inline-flex items-center rounded-full border text-[11px] {pill}", "{it.status}" }
                            span { class: "shrink-0 w-[46px] text-right text-muted text-[12px]", "{when(it.at)}" }
                        }
                        div { class: "pl-5 pt-0.5 text-fg text-[12.5px] truncate", "{it.first_line}" }
                        if let Some(t) = shown {
                            pre { class: "mail-text ml-5 mt-2 p-3 rounded-[8px] bg-bg border border-line text-fg text-[12px] whitespace-pre-wrap break-words font-mono", "{t}" }
                        }
                    }
                }
            }
        }
    }
}

/// One message with nobody to return it to: its folder and file, who it says it is from, why, its words, and
/// Dismiss (for good).
#[component]
fn NoSenderCard(item: wire::mail::NoSenderMail, on_note: EventHandler<Option<String>>) -> Element {
    let from = if item.header.from.is_empty() { "no sender".to_owned() } else { format!("from {}", item.header.from) };
    let file_time = wire::mail::file_time(&item.file).map(|(_, _, _, h, m)| format!("{h:02}:{m:02}")).unwrap_or_default();
    let key = item.key.clone();
    rsx! {
        div { class: "no-sender-card mb-3 rounded-[10px] border border-yellow/45 border-l-[3px] border-l-yellow bg-yellow/10 px-4 py-3",
            "data-key": "{item.key}",
            div { class: "flex items-center gap-2",
                span { class: "text-yellow flex", Envelope {} }
                span { class: "text-fg-strong font-semibold text-[13px]", "{from}" }
                span { class: "text-muted text-[12px]", "{item.header.kind}" }
                span { class: "ml-auto text-muted text-[12px]", "{file_time}" }
            }
            div { class: "no-sender-why text-yellow text-[12px] mt-1", "{item.why}" }
            div { class: "text-fg text-[13px] mt-2 whitespace-pre-wrap break-words", "{item.words}" }
            div { class: "font-mono text-[11.5px] text-fg-dim mt-2 break-all", title: "{item.path}", "{item.key}" }
            div { class: "flex flex-wrap gap-2 mt-3",
                button { class: "no-sender-dismiss h-8 px-4 rounded-[8px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60",
                    title: "Take it off this list for good; the mail itself stays where it is",
                    onclick: move |e| {
                        if !real(&e) {
                            return;
                        }
                        let k = key.clone();
                        spawn(async move {
                            on_note.call(ask(MailOp::Dismiss { key: k }).await.err());
                        });
                    },
                    "Dismiss"
                }
            }
        }
    }
}

/// One held message: who sent it, its project and that it is not granted, its words and file, and the
/// owner's three answers.
#[component]
fn HeldCard(item: wire::mail::HeldMail, on_note: EventHandler<Option<String>>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let grant_to = item.sender_project.as_ref().map(|p| project_name(&ctx, p));
    let needs = if item.header.needs_reply() { " · needs reply" } else { "" };
    let file_time = wire::mail::file_time(&item.file).map(|(_, _, _, h, m)| format!("{h:02}:{m:02}")).unwrap_or_default();
    let answer = move |e: Event<MouseData>, op: MailOp| {
        if !real(&e) {
            return;
        }
        spawn(async move {
            on_note.call(ask(op).await.err());
        });
    };
    let (i1, i2, i3) = (item.id.clone(), item.id.clone(), item.id.clone());
    rsx! {
        div { class: "held-card mb-3 rounded-[10px] border border-yellow/45 border-l-[3px] border-l-yellow bg-yellow/10 px-4 py-3",
            "data-file": "{item.file}", "data-held": "{item.id}",
            div { class: "flex items-center gap-2",
                span { class: "text-yellow flex", Envelope {} }
                span { class: "text-fg-strong font-semibold text-[13px]", "from {item.header.from}" }
                span { class: "text-muted text-[12px]", "{item.header.kind}{needs}" }
                span { class: "ml-auto text-muted text-[12px]", "{file_time}" }
            }
            div { class: "held-why text-yellow text-[12px] mt-1", "{item.why}" }
            div { class: "text-fg text-[13px] mt-2 whitespace-pre-wrap break-words", "{item.words}" }
            div { class: "font-mono text-[11.5px] text-fg-dim mt-2 break-all", title: "{item.path}", "{item.file}" }
            div { class: "flex flex-wrap gap-2 mt-3",
                if let Some(p) = grant_to {
                    button { class: "held-grant h-8 px-4 rounded-[8px] bg-blue text-bg font-semibold text-[12.5px] cursor-pointer",
                        title: "Grant: this project's chats and that project's hear each other, both ways; this message and what follows go in",
                        onclick: move |e| answer(e, MailOp::Grant { held_id: Some(i1.clone()), session_id: None, project: None }),
                        "Grant {p}"
                    }
                }
                button { class: "held-deliver h-8 px-4 rounded-[8px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60",
                    title: "This one message goes in; the next from there is held again",
                    onclick: move |e| answer(e, MailOp::Deliver { held_id: i2.clone() }),
                    "Deliver this one"
                }
                button { class: "held-refuse h-8 px-4 rounded-[8px] border border-red/40 bg-card text-red text-[12.5px] cursor-pointer hover:border-red",
                    title: "Not delivered: the sending chat gets a short mail back",
                    onclick: move |e| answer(e, MailOp::Refuse { held_id: i3.clone() }),
                    "Refuse"
                }
            }
        }
    }
}

/// Talks with: this project's mailboxes, the projects granted (Take back), and Grant another project….
#[component]
fn TalksWith(session: String, on_note: EventHandler<Option<String>>) -> Element {
    let ctx = use_context::<PaneCtx>();
    let mail = use_context::<MailCtx>();
    let mut picking = use_signal(|| false);
    let state = mail.state.read().clone();
    let mine = projects_of(&ctx, &session);
    let sessions = ctx.sessions.read().sessions.clone();
    let chat_of = |sid: &str| sessions.iter().find(|e| e.session_id.0.as_ref() == sid).cloned();
    let boxes_in = |pid: &str| -> Vec<(String, Option<wire::SessionEntry>)> {
        let w = ctx.ws.read();
        let Some(p) = w.projects.iter().find(|p| p.id == pid) else { return vec![] };
        state.mailboxes.iter().filter(|m| m.session_id != session && p.has(&m.session_id)).map(|m| (m.name.clone(), chat_of(&m.session_id))).collect()
    };
    if mine.is_empty() {
        return rsx! { div { class: "talks-none text-faint text-[12.5px] py-4", "This chat is in no project: it hears no other chat by itself; held mail waits for Deliver this one. Add it to a project to let that project's chats reach it." } };
    }
    let mine_ids: Vec<String> = mine.iter().map(|p| p.0.clone()).collect();
    let grants: Vec<(wire::mail::MailGrant, String)> = state
        .grants
        .iter()
        .filter_map(|g| {
            if mine_ids.contains(&g.a) && !mine_ids.contains(&g.b) {
                Some((g.clone(), g.b.clone()))
            } else if mine_ids.contains(&g.b) && !mine_ids.contains(&g.a) {
                Some((g.clone(), g.a.clone()))
            } else {
                None
            }
        })
        .filter(|g| !crate::safeshare::project_absent(Some(&g.1)))
        .collect();
    let granted: Vec<String> = grants.iter().map(|g| g.1.clone()).collect();
    let others: Vec<(String, String)> = ctx.ws.read().projects.iter().filter(|p| !mine_ids.contains(&p.id) && !granted.contains(&p.id) && !crate::safeshare::project_absent(Some(&p.id))).map(|p| (p.id.clone(), p.name.clone())).collect();
    let answer = move |e: Event<MouseData>, op: MailOp| {
        if !real(&e) {
            return;
        }
        spawn(async move {
            on_note.call(ask(op).await.err());
        });
    };
    rsx! {
        for (pid, pname) in mine.iter() {
            div { key: "{pid}", class: "text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pt-1 pb-2", "This project · {pname}" }
            {
                let list = boxes_in(pid);
                rsx! {
                    if list.is_empty() {
                        div { class: "text-faint text-[12px] pb-3", "No other chat of this project has a mailbox yet." }
                    }
                    for (name, chat) in list {
                        div { key: "{name}", class: "talks-mailbox flex items-center gap-3 py-2 border-b border-raised", "data-name": "{name}",
                            span { class: "text-cyan flex", Envelope {} }
                            span { class: "font-mono text-[12.5px] text-fg w-[160px] truncate", "{name}" }
                            if let Some(c) = chat {
                                super::icon_picker::ChatMark { icon: c.icon.clone(), kind: c.kind, size: 18, agent: c.agent.0.to_string() }
                                span { class: "text-fg text-[12.5px] truncate", "{c.shown_name()}" }
                            }
                        }
                    }
                }
            }
        }
        div { class: "text-faint text-[10.5px] font-bold tracking-[.12em] uppercase pt-5 pb-2", "Granted by you" }
        if grants.is_empty() {
            div { class: "text-faint text-[12px] pb-2", "No other project yet." }
        }
        for (g, other) in grants.iter() {
            {
                let gid = g.id.clone();
                let date = g.at.get(..10).unwrap_or("").to_owned();
                let list = boxes_in(other);
                rsx! {
                    div { key: "{g.id}", class: "talks-grant mb-2 rounded-[10px] border border-line2 bg-card px-4 py-3", "data-project": "{other}",
                        div { class: "flex items-center gap-3",
                            span { class: "min-w-0 truncate text-fg-strong font-semibold text-[13px]", "{project_name(&ctx, other)}" }
                            span { class: "shrink-0 whitespace-nowrap text-muted text-[12px]", "both ways · {date}" }
                            button { class: "grant-takeback ml-auto shrink-0 whitespace-nowrap h-8 px-3.5 rounded-[8px] border border-red/40 bg-bg text-red text-[12.5px] cursor-pointer hover:border-red",
                                title: "Take the grant back: mail between the two projects is held again",
                                onclick: move |e| answer(e, MailOp::TakeBack { grant_id: gid.clone() }),
                                "Take back"
                            }
                        }
                        for (name, chat) in list {
                            div { key: "{name}", class: "flex items-center gap-3 pt-2",
                                span { class: "text-cyan flex", Envelope {} }
                                span { class: "font-mono text-[12px] text-fg w-[140px] truncate", "{name}" }
                                if let Some(c) = chat {
                                    super::icon_picker::ChatMark { icon: c.icon.clone(), kind: c.kind, size: 18, agent: c.agent.0.to_string() }
                                    span { class: "text-fg text-[12px] truncate", "{c.shown_name()}" }
                                }
                            }
                        }
                    }
                }
            }
        }
        div { class: "relative pt-3",
            button { class: "grant-another h-8 px-4 rounded-[8px] border border-line2 bg-card text-fg text-[12.5px] cursor-pointer hover:border-blue/60 disabled:opacity-50",
                disabled: others.is_empty(),
                title: if others.is_empty() { "Every other project is granted already" } else { "Let another project's chats and this project's hear each other" },
                onclick: move |_| picking.toggle(),
                "Grant another project…"
            }
            if picking() && !others.is_empty() {
                div { class: "grant-menu mt-1 w-[280px] rounded-[9px] border border-line2 bg-panel p-1 shadow-[0_12px_30px_rgba(0,0,0,.5)]",
                    for (pid, pname) in others.iter() {
                        {
                            let (pid, s) = (pid.clone(), session.clone());
                            rsx! {
                                div { key: "{pid}", class: "grant-pick flex items-center h-8 px-3 rounded-[7px] text-fg text-[12.5px] cursor-pointer hover:bg-raised", "data-project": "{pid}",
                                    onclick: move |e| { picking.set(false); answer(e, MailOp::Grant { held_id: None, session_id: Some(s.clone()), project: Some(pid.clone()) }) },
                                    "{pname}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Mail in the thread: a card on the left, apart from the owner's messages on the right; who it is from,
/// its type, whether it needs a reply, what it answers, its words and its file.
///
/// Safe-Share: a private project's mail card (from one of its chats or projects) is absent in a window that is on.
#[component]
pub fn MailCard(mail: MailMeta, mid_turn: bool) -> Element {
    let gone = crate::safeshare::project_absent(mail.project.as_deref())
        || mail.sender_chat.as_deref().is_some_and(|c| crate::safeshare::absent(Some(c), &[]));
    if gone {
        return rsx! {};
    }
    rsx! { MailCardInner { mail, mid_turn } }
}

#[component]
fn MailCardInner(mail: MailMeta, mid_turn: bool) -> Element {
    let mut text = use_signal(|| None::<String>);
    let h = &mail.header;
    let mut bits: Vec<String> = vec![];
    if !h.kind.is_empty() {
        bits.push(h.kind.clone());
    }
    if h.needs_reply() {
        bits.push("needs reply".into());
    }
    if !h.re.is_empty() && h.re != "-" {
        bits.push(format!("answers {}", h.re));
    }
    if !h.touches.is_empty() && h.touches != "-" {
        bits.push(format!("touches {}", h.touches));
    }
    let bits = bits.join(" · ");
    let from = if h.from.is_empty() { "an unnamed sender".to_owned() } else { h.from.clone() };
    let path = mail.path.clone();
    rsx! {
        div { class: "mail-row-wrap flex justify-start min-w-0",
            div { class: "mail-card min-w-0 max-w-[min(720px,88%)] rounded-[10px] border border-cyan/35 border-l-[3px] border-l-cyan bg-cyan/10 px-4 py-3",
                "data-from": "{h.from}", "data-file": "{mail.file}", "data-mid-turn": if mid_turn { "yes" } else { "no" },
                div { class: "flex items-baseline gap-2 flex-wrap",
                    span { class: "inline-flex items-center gap-1.5 text-cyan font-semibold text-[12.5px]", Envelope {} "mail" }
                    span { class: "text-fg-strong font-semibold text-[13px]", "from {from}" }
                    if let Some(p) = &mail.project {
                        span { class: "text-muted text-[12px]", "{p}" }
                    }
                    if !bits.is_empty() {
                        span { class: "text-muted text-[12px]", "· {bits}" }
                    }
                    if mid_turn {
                        span { class: "ml-auto text-blue text-[11px] font-semibold", "sent mid-turn" }
                    }
                }
                div { class: "text-fg-strong text-[13.5px] mt-2 whitespace-pre-wrap break-words", "{mail.words}" }
                div { class: "flex items-center gap-3 mt-2.5",
                    button { class: "mail-file font-mono text-[11.5px] text-blue underline underline-offset-2 decoration-blue/50 break-all text-left cursor-pointer hover:text-fg-strong",
                        title: "{mail.path} · show the whole file",
                        onclick: move |_| {
                            if text.peek().is_some() {
                                text.set(None);
                                return;
                            }
                            let p = path.clone();
                            spawn(async move {
                                let t = match ask(MailOp::Read { path: p }).await {
                                    Ok(v) => v.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_owned(),
                                    Err(e) => e,
                                };
                                text.set(Some(t));
                            });
                        },
                        "{mail.file}"
                    }
                    span { class: "ml-auto shrink-0 text-muted text-[12px] font-mono", "to-{mail.mailbox}" }
                }
                if let Some(t) = text() {
                    pre { class: "mail-text mt-2 p-3 rounded-[8px] bg-bg border border-line text-fg text-[12px] whitespace-pre-wrap break-words font-mono", "{t}" }
                }
            }
        }
    }
}
