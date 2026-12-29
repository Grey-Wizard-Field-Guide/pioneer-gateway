use dioxus::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Idle,
    Pending,
    Copied,
    Manual,
}

async fn copy(reference: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let clipboard = window.navigator().clipboard();
    if clipboard.is_undefined() || clipboard.is_null() {
        return false;
    }
    JsFuture::from(clipboard.write_text(reference))
        .await
        .is_ok()
}

fn select_reference() {
    if let Some(input) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|e| e.dyn_into::<web_sys::HtmlInputElement>().ok())
    {
        input.select();
    }
}

/// Use durable identity, independent of board rank, title or current project selection.
#[component]
pub fn TicketId(project: String, kind: &'static str, id: String) -> Element {
    let prefix = if kind == "decision" { "dec" } else { kind };
    let short = id.strip_prefix(&format!("{prefix}-")).unwrap_or(&id);
    let len = short.chars().count();
    let display = if len > 17 {
        format!(
            "{}…{}",
            short.chars().take(5).collect::<String>(),
            short.chars().skip(len - 11).collect::<String>()
        )
    } else {
        short.to_string()
    };
    let reference = format!("{project}/{kind}/{id}");
    rsx! {CopyControl{reference,display,kind}}
}

#[component]
pub fn CopyControl(reference: String, display: String, kind: &'static str) -> Element {
    let mut status = use_signal(|| Status::Idle);
    let mut attempt = use_signal(|| 0u64);
    let mut trigger = use_signal(|| None::<std::rc::Rc<MountedData>>);
    let dismiss = use_callback(move |_: ()| {
        status.set(Status::Idle);
        if let Some(button) = trigger.peek().clone() {
            spawn(async move {
                let _ = button.set_focus(true).await;
            });
        }
    });
    let link = kind == "link";
    let compact = cfg!(feature = "compact_id");
    let accessible = if link {
        format!("Copy link {reference}")
    } else {
        format!("Copy {kind} ID {reference}")
    };
    let value = reference.clone();
    let current = *status.read();
    let label = match current {
        Status::Idle if link => "Copy link",
        Status::Idle => "Copy",
        Status::Pending => "…",
        Status::Copied if link => "Copied link",
        Status::Copied => "Copied",
        Status::Manual => "Retry",
    };
    rsx! {
        span {
            class: if compact {"hub-ticket hub-compact"} else {"hub-ticket"},
            onclick: move |ev| ev.stop_propagation(),
            onkeydown: move |ev| {
                ev.stop_propagation();
                if cfg!(feature = "deep_links") && current == Status::Manual && ev.key() == Key::Escape {
                    ev.prevent_default();
                    dismiss.call(());
                }
            },
            button {
                r#type: "button",
                onmounted: move |ev| trigger.set(Some(ev.data())),
                title: "{reference}",
                "data-copy-ref": (!link).then(||reference.clone()),
                "data-copy-link": link.then(||reference.clone()),
                "aria-label": "{accessible}",
                "aria-busy": current == Status::Pending,
                disabled: !link && current == Status::Pending,
                onclick: move |ev| {
                    ev.stop_propagation();
                    if current==Status::Pending{return}
                    let text = value.clone();
                    let token = attempt() + 1;
                    attempt.set(token);
                    status.set(Status::Pending);
                    spawn(async move {
                        if copy(&text).await {
                            status.set(Status::Copied);
                            gloo_timers::future::TimeoutFuture::new(1800).await;
                            if attempt() == token { status.set(Status::Idle); }
                        } else { status.set(Status::Manual); }
                    });
                },
                if !link {span { class: "hub-ticket-id", "{display}" }}
                if compact {
                    CopyIcon { link, copied: current == Status::Copied }
                }
                span {
                    class: if compact && !link && current != Status::Manual {"hub-ticket-action copy-live"} else {"hub-ticket-action"},
                    "aria-live": "polite", "{label}"
                }
            }
            if current == Status::Manual {
                span { role: "status", "Clipboard unavailable. Select and copy:" }
                input {
                    "aria-label": if link {"Link to copy"} else {"Ticket reference"},
                    readonly: true,
                    onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                    onfocus: move |_| select_reference(),
                    onclick: move |_| select_reference(),
                    value: "{reference}",
                }
                if cfg!(feature = "deep_links") {
                    button { r#type: "button", onclick: move |_| dismiss.call(()), "Dismiss" }
                }
            }
        }
    }
}

#[component]
fn CopyIcon(link: bool, copied: bool) -> Element {
    let shape = if copied {
        "M4 12 L10 18 L20 6"
    } else if link {
        "M9 15l6-6m-5-2 2-2a5 5 0 0 1 7 7l-2 2m-3 3-2 2a5 5 0 0 1-7-7l2-2"
    } else {
        "M8 8h13v13H8z M16 5V3H3v13h2"
    };
    rsx! {
        svg {
            "aria-hidden":"true",view_box:"0 0 24 24",width:"16",height:"16",
            fill:"none",stroke:if copied {"var(--green)"}else{"var(--cyan)"},stroke_width:"2",
            stroke_linecap:"round",stroke_linejoin:"round",path{d:"{shape}"}
        }
    }
}
