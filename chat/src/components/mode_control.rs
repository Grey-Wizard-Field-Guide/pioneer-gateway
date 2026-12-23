//! The session's mode, by the agent's own names, never a common set: a pill in the composer that
//! opens the list, and Shift Tab to the next. An agent that reports its options (Codex, Claude)
//! is read from its `mode` option, with its other choices (Codex's Collaboration mode) under it;
//! one with legacy modes (our harness) from those. The agent pill beside it holds model and effort.

use agent_client_protocol_schema::v1::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOptions, SessionId,
    SessionModeState,
};
use dioxus::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wire::AgentKind;

use super::AgentIcon;
use crate::model::ChatIntent;

/// A select option's (value, name, description) choices and its current value.
pub fn select(o: &SessionConfigOption) -> Option<(Vec<(String, String, Option<String>)>, String)> {
    let SessionConfigKind::Select(s) = &o.kind else { return None };
    let list = match &s.options {
        SessionConfigSelectOptions::Ungrouped(v) => v.iter().map(|c| (c.value.0.to_string(), c.name.clone(), c.description.clone())).collect(),
        SessionConfigSelectOptions::Grouped(g) => g
            .iter()
            .flat_map(|g| g.options.iter().map(|c| (c.value.0.to_string(), c.name.clone(), c.description.clone())))
            .collect(),
        _ => vec![],
    };
    Some((list, s.current_value.0.to_string()))
}

fn by_category<'a>(options: &'a [SessionConfigOption], cat: &SessionConfigOptionCategory) -> Option<&'a SessionConfigOption> {
    options.iter().find(|o| o.category.as_ref() == Some(cat) && matches!(o.kind, SessionConfigKind::Select(_)))
}

/// The intent that steps to the next mode, in the agent's order.
pub fn next_mode(session: &SessionId, options: Option<&[SessionConfigOption]>, modes: Option<&SessionModeState>) -> Option<ChatIntent> {
    if let Some(o) = options.and_then(|o| by_category(o, &SessionConfigOptionCategory::Mode)) {
        let (list, current) = select(o)?;
        let i = list.iter().position(|(v, _, _)| *v == current).unwrap_or(0);
        let (next, _, _) = list.get((i + 1) % list.len().max(1))?;
        return Some(ChatIntent::SetConfigOption { session_id: session.clone(), config_id: o.id.0.to_string(), value: next.clone() });
    }
    let m = modes?;
    let ids: Vec<&str> = m.available_modes.iter().map(|x| x.id.0.as_ref()).collect();
    let i = ids.iter().position(|id| *id == m.current_mode_id.0.as_ref())?;
    ids.get((i + 1) % ids.len()).map(|s| ChatIntent::SetMode { session_id: session.clone(), mode_id: s.to_string() })
}

/// One section of a menu: a header, then the choices with a check on the current one.
#[component]
fn Choices(
    title: String,
    list: Vec<(String, String, Option<String>)>,
    current: String,
    #[props(default)] warn_bypass: bool,
    on_pick: EventHandler<String>,
) -> Element {
    rsx! {
        div { class: "flex items-center px-2.5 pt-1.5 pb-1 text-faint text-[11px] font-semibold tracking-wide uppercase", "{title}" }
        for (value, name, desc) in list {
            {
                let on = value == current;
                let v = value.clone();
                let bypass = warn_bypass && wire::perms::is_bypass_mode(&value);
                rsx! {
                    div { key: "{value}", "data-value": "{value}", "data-on": if on { "yes" } else { "no" },
                        class: if on { "mode-choice flex gap-2 px-2.5 py-1.5 rounded-[7px] bg-raised shadow-[inset_2px_0_0_var(--color-blue)] cursor-pointer" } else { "mode-choice flex gap-2 px-2.5 py-1.5 rounded-[7px] hover:bg-raised cursor-pointer" },
                        onclick: move |_| on_pick.call(v.clone()),
                        span { class: "w-3 text-blue text-[12px]", if on { "✓" } }
                        div { class: "min-w-0 flex-1",
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                span { class: "text-fg-strong text-[12.5px]", "{name}" }
                                if bypass {
                                    span { class: "text-[10px] font-semibold px-1.5 py-px rounded-[4px] border border-yellow/70 text-yellow", "skips Pioneer checks" }
                                }
                            }
                            if let Some(d) = desc { div { class: "text-faint text-[11.5px]", "{d}" } }
                        }
                    }
                }
            }
        }
    }
}

/// A list opened from a control in the message box's row, kept inside the window (in a short window the
/// model list ran past the top, its first choices out of reach) and inside its own pane (a pane below would be
/// drawn over it): it opens above the control or below it, wherever there is more room (above when it fits
/// there), its height capped to that room, scrolling inside, with the chosen item scrolled into view. Placed
/// again when the window is resized.
fn fit_to_room(el: &web_sys::Element) {
    let (Some(w), Some(he), Some(anchor)) = (web_sys::window(), el.dyn_ref::<web_sys::HtmlElement>(), el.parent_element()) else { return };
    let vh = w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
    if vh <= 0.0 {
        return;
    }
    let st = he.style();
    let _ = st.remove_property("max-height");
    let a = anchor.get_bounding_client_rect();
    // The room: the window, and within it the pane the control is in.
    let (lo, hi) = match el.closest(".pane").ok().flatten().map(|p| p.get_bounding_client_rect()) {
        Some(p) => (p.top().max(0.0), p.bottom().min(vh)),
        None => (0.0, vh),
    };
    let (gap, pad) = (8.0, 8.0);
    let above = (a.top() - lo - gap - pad).max(0.0);
    let below = (hi - a.bottom() - gap - pad).max(0.0);
    // Its whole height: contents and border.
    let whole = el.scroll_height() as f64 + (he.offset_height() - he.client_height()) as f64;
    let up = whole <= above || above >= below;
    let (put, clear) = if up { ("bottom", "top") } else { ("top", "bottom") };
    let _ = st.set_property(put, &format!("calc(100% + {gap}px)"));
    let _ = st.set_property(clear, "auto");
    let _ = st.set_property("max-height", &format!("{}px", (if up { above } else { below }).floor()));
    let _ = st.set_property("overflow-y", "auto");
    if let Ok(Some(on)) = el.query_selector("[data-on='yes']") {
        if let Some(on) = on.dyn_ref::<web_sys::HtmlElement>() {
            let top = on.offset_top() - (he.client_height() - on.offset_height()) / 2;
            el.set_scroll_top(top.max(0));
        }
    }
}

type OnResize = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;

/// The list's box: placed by [`fit_to_room`] as it opens and on every resize while it is open. A click anywhere
/// outside it (the message box included) or Esc closes it and does nothing else (it stayed open), as the
/// Editor's other menus close: a backdrop under it takes the click; the list takes the keys as it opens.
#[component]
fn RoomMenu(class: String, on_close: EventHandler<()>, children: Element) -> Element {
    let held: OnResize = use_hook(|| Rc::new(RefCell::new(None)));
    use_drop({
        let held = held.clone();
        move || {
            if let (Some(cb), Some(w)) = (held.borrow_mut().take(), web_sys::window()) {
                let _ = w.remove_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
            }
        }
    });
    rsx! {
        div { class: "menu-backdrop fixed inset-0 z-30", onclick: move |_| on_close.call(()), oncontextmenu: move |e| { e.prevent_default(); on_close.call(()); } }
        div { class: "{class} absolute outline-none", tabindex: "0",
            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { e.stop_propagation(); on_close.call(()) },
            onmounted: move |e: MountedEvent| {
                let Some(el) = e.data().downcast::<web_sys::Element>().cloned() else { return };
                fit_to_room(&el);
                if let Some(h) = el.dyn_ref::<web_sys::HtmlElement>() {
                    let _ = h.focus();
                }
                let Some(w) = web_sys::window() else { return };
                let cb = Closure::<dyn FnMut()>::new(move || fit_to_room(&el));
                let _ = w.add_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
                if let Some(old) = held.borrow_mut().replace(cb) {
                    let _ = w.remove_event_listener_with_callback("resize", old.as_ref().unchecked_ref());
                }
            },
            {children}
        }
    }
}

#[component]
pub fn ModeControl(
    session: SessionId,
    #[props(default)] options: Option<Vec<SessionConfigOption>>,
    #[props(default)] modes: Option<SessionModeState>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let mut open = use_signal(|| false);
    let opts = options.clone().unwrap_or_default();
    let mode_opt = by_category(&opts, &SessionConfigOptionCategory::Mode).cloned();
    // The mode's choices and current value, from the option if there is one, else legacy modes.
    let (list, current) = match &mode_opt {
        Some(o) => select(o).unwrap_or_default(),
        None => match &modes {
            Some(m) => (
                m.available_modes.iter().map(|x| (x.id.0.to_string(), x.name.clone(), x.description.clone())).collect(),
                m.current_mode_id.0.to_string(),
            ),
            None => return rsx! {},
        },
    };
    let current_name = list.iter().find(|(v, _, _)| *v == current).map(|(_, n, _)| n.clone()).unwrap_or(current.clone());
    // Other choices that shape how the agent works (not model or effort): Codex's Collaboration mode.
    let extra: Vec<SessionConfigOption> = opts
        .iter()
        .filter(|o| matches!(&o.category, Some(SessionConfigOptionCategory::Other(_))) || (o.category.is_none() && matches!(o.kind, SessionConfigKind::Select(_))))
        .filter(|o| o.id.0.as_ref().contains("mode") || o.name.to_lowercase().contains("mode"))
        .cloned()
        .collect();
    let pick_mode = {
        let session = session.clone();
        let mode_id = mode_opt.as_ref().map(|o| o.id.0.to_string());
        move |v: String| {
            open.set(false);
            on_intent.call(match &mode_id {
                Some(id) => ChatIntent::SetConfigOption { session_id: session.clone(), config_id: id.clone(), value: v },
                None => ChatIntent::SetMode { session_id: session.clone(), mode_id: v },
            });
        }
    };
    let sandbox_on = try_consume_context::<crate::perms::PermsCtx>().is_some_and(|c| c.state.read().sandbox_enabled);
    let in_bypass = sandbox_on && wire::perms::is_bypass_mode(&current);
    rsx! {
        div { class: "relative",
            button {
                class: if in_bypass {
                    "mode-pill h-[26px] inline-flex items-center gap-[7px] pl-2.5 pr-[5px] rounded-[13px] bg-yellow/10 border border-yellow/70 text-yellow text-[12px] whitespace-nowrap cursor-pointer"
                } else {
                    "mode-pill h-[26px] inline-flex items-center gap-[7px] pl-2.5 pr-[5px] rounded-[13px] bg-card border border-line2 text-fg text-[12px] whitespace-nowrap cursor-pointer"
                },
                title: if in_bypass {
                    "This agent mode skips Pioneer's approval checks. Switch back to Default / Ask mode for full protection."
                } else {
                    "Change agent mode"
                },
                onclick: move |_| open.toggle(),
                if in_bypass {
                    span { class: "text-yellow font-bold", "⚠" }
                }
                span { class: "mode-name", "{current_name}" }
                span { class: "text-faint", "▾" }
                span { class: "kbd", "⇧ Tab" }
            }
            if open() {
                div { class: "menu-backdrop fixed inset-0 z-30", onclick: move |_| open.set(false), oncontextmenu: move |e| { e.prevent_default(); open.set(false); } }
                div { class: "mode-menu absolute bottom-[34px] left-0 w-[360px] max-h-[60vh] overflow-y-auto rounded-[10px] border border-line2 bg-panel p-1.5 z-40 shadow-xl outline-none", tabindex: "0",
                    onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { e.stop_propagation(); open.set(false) },
                    onmounted: move |e: MountedEvent| super::chat_actions::focus_on_mount(e),
                    div { class: "flex items-center px-2.5 pt-1 text-faint text-[11px]",
                        span { class: "ml-auto", span { class: "kbd", "⇧ Tab" } " next" }
                    }
                    Choices { title: "Mode", list, current, warn_bypass: true, on_pick: pick_mode }
                    for o in extra {
                        {
                            let (l, c) = select(&o).unwrap_or_default();
                            let session = session.clone();
                            let id = o.id.0.to_string();
                            rsx! {
                                div { key: "{o.id.0}", class: "border-t border-line mt-1 pt-1",
                                    Choices { title: o.name.clone(), list: l, current: c,
                                        on_pick: move |v| { open.set(false); on_intent.call(ChatIntent::SetConfigOption { session_id: session.clone(), config_id: id.clone(), value: v }); } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The agent's pill: its icon and name, its model and effort; a click opens their choices.
#[component]
pub fn AgentPill(
    session: SessionId,
    kind: AgentKind,
    label: String,
    #[props(default)] options: Option<Vec<SessionConfigOption>>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    let mut open = use_signal(|| false);
    let opts = options.unwrap_or_default();
    let shown: Vec<SessionConfigOption> = [SessionConfigOptionCategory::Model, SessionConfigOptionCategory::ThoughtLevel]
        .iter()
        .filter_map(|c| by_category(&opts, c).cloned())
        .collect();
    let summary: Vec<String> = shown
        .iter()
        .filter_map(|o| {
            let (l, c) = select(o)?;
            l.iter().find(|(v, _, _)| *v == c).map(|(_, n, _)| n.clone()).or(Some(c))
        })
        .collect();
    rsx! {
        div { class: "relative min-w-0 shrink",
            button { class: "agent-pill h-[26px] max-w-full inline-flex items-center gap-[7px] pl-1.5 pr-2.5 rounded-[13px] bg-card border border-line2 text-fg text-[12px] whitespace-nowrap cursor-pointer overflow-hidden",
                onclick: move |_| open.toggle(),
                AgentIcon { kind, size: 15 }
                "{label}"
                if !summary.is_empty() {
                    span { class: "agent-model text-faint max-w-[220px] min-w-0 truncate", "· {summary.join(\" · \")}" }
                    span { class: "agent-caret text-faint shrink-0", "▾" }
                }
            }
            if open() && !shown.is_empty() {
                RoomMenu { class: "agent-menu left-0 w-[340px] overflow-y-auto rounded-[10px] border border-line2 bg-panel p-1.5 z-40 shadow-xl", on_close: move |_| open.set(false),
                    for o in shown {
                        {
                            let (l, c) = select(&o).unwrap_or_default();
                            let session = session.clone();
                            let id = o.id.0.to_string();
                            rsx! {
                                div { key: "{o.id.0}",
                                    Choices { title: o.name.clone(), list: l, current: c,
                                        on_pick: move |v| { open.set(false); on_intent.call(ChatIntent::SetConfigOption { session_id: session.clone(), config_id: id.clone(), value: v }); } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
