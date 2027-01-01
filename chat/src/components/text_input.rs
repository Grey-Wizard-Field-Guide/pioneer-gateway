//! Shared default-in voice text-input primitives (`VoiceTextInput`, `VoiceTextArea`,
//! `FieldMicButton`) and the root-mounted `UniversalDictationOverlay` (`dictation-everywhere`).
//!
//! - Every screen or Pioneer App that renders `VoiceTextInput` / `VoiceTextArea` gets inline
//!   voice dictation automatically (mic button + live status cue + cursor/selection preservation +
//!   hotkey/hold-Space support) without per-screen plumbing.
//! - Every OTHER eligible `<input>` / `<textarea>` anywhere in Pioneer (modals, dialogs, settings,
//!   search bars, rename inputs, and same-origin embedded Pioneer App iframes) gets default-in
//!   voice dictation automatically via `UniversalDictationOverlay` + `hold_space::FieldHook`.
//! - Sensitive fields (`type="password"`, `autocomplete="*-password"`, `data-no-dictation="true"`,
//!   disabled/readonly controls) are automatically excluded.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dioxus::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};

use crate::components::hold_space::{self, FieldHook, FieldKey};
use crate::field_dictation::{
    FieldDictationCtx, FieldDictationUiState, INLINE_MIC_ATTR,
    is_dictatable_element, is_dictatable_input, lookup_element, register_element, viewport_rect_of,
};
use crate::model::{ChatIntent, Section};

/// Root signal bridge provided by `main.rs` and wrapped into [`FieldDictationCtx`] inside `ChatPage`.
#[derive(Clone, Copy)]
pub struct FieldDictationUiSignal(pub Signal<FieldDictationUiState>);

const FAST_RELEASE_DEBOUNCE_MS: i32 = 40;
const FAST_BRIEF_TAP_MS: f64 = 120.0;

#[derive(Clone)]
struct FieldRun {
    started_at: f64,
    downs: u32,
    ups: bool,
    from_space_hold: bool,
}

fn focus_element(el: &web_sys::Element) {
    if el.namespace_uri().as_deref().is_none_or(|ns| ns == "http://www.w3.org/1999/xhtml") {
        let _ = el.unchecked_ref::<web_sys::HtmlElement>().focus();
    }
}

fn is_element_focused(el: &web_sys::Element) -> bool {
    el.owner_document()
        .and_then(|d| d.active_element())
        .is_some_and(|a| {
            let n1: &web_sys::Node = a.as_ref();
            let n2: &web_sys::Node = el.as_ref();
            n1 == n2
        })
}

fn toggle_field_mic(ctx: FieldDictationCtx, el: &web_sys::Element) {
    let tid = register_element(el);
    let dict = ctx.dictation.peek().clone();
    let active = ctx.state.peek().active_target;
    if dict.listening && active == Some(tid) {
        ctx.on_intent.call(ChatIntent::StopDictation { discard: false });
        return;
    }
    if dict.listening {
        // Stop an existing recording on another target cleanly before starting this one.
        ctx.on_intent.call(ChatIntent::StopDictation { discard: false });
    }
    if !is_element_focused(el) {
        focus_element(el);
    }
    {
        let mut st = ctx.state;
        let mut w = st.write();
        w.focused_target = Some(tid);
        w.focused_inline = el.has_attribute(INLINE_MIC_ATTR);
        w.focused_rect = viewport_rect_of(el);
        w.hold_talking = false;
        w.release_hint.clear();
    }
    ctx.on_intent.call(ChatIntent::StartFieldDictation { target_id: tid });
}

/// Compact reusable mic SVG icon matching Pioneer Editor's composer glyph.
#[component]
fn MicGlyph(#[props(default = 14)] size: u32) -> Element {
    rsx! {
        svg {
            width: "{size}",
            height: "{size}",
            view_box: "0 0 16 16",
            "aria-hidden": "true",
            rect { x: "5.6", y: "1.8", width: "4.8", height: "8", rx: "2.4", fill: "none", stroke: "currentColor", stroke_width: "1.4" }
            path { d: "M3.4 7.6a4.6 4.6 0 0 0 9.2 0M8 12.2v2.2", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round" }
        }
    }
}

/// Shared default-in single-line text input primitive with embedded voice dictation affordance.
///
/// Drop-in replacement for `input { r#type: "text", ... }`: preserves existing CSS classes,
/// `maxlength`, `placeholder`, and `oninput`, while adding a subtle inline mic button and live
/// dictation status cue whenever `dictation-everywhere` is enabled (opt-out via `dictation: Some(false)`
/// or `input_type: "password"`).
#[component]
pub fn VoiceTextInput(
    value: String,
    oninput: EventHandler<FormEvent>,
    #[props(default)] class: String,
    #[props(default)] wrapper_class: String,
    #[props(default)] placeholder: String,
    #[props(default = "text".to_owned())] input_type: String,
    #[props(default)] maxlength: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default)] readonly: bool,
    #[props(default)] autocomplete: String,
    #[props(default)] aria_label: Option<String>,
    #[props(default)] dictation: Option<bool>,
) -> Element {
    let feature_on = crate::agents::on(wire::devflags::DICTATION_EVERYWHERE);
    let dictation_on = try_use_context::<crate::prefs::PrefsCtx>()
        .is_none_or(|p| p.state.read().settings.switches.dictation);
    let hotkey = try_use_context::<crate::prefs::PrefsCtx>()
        .map(|p| p.state.read().settings.dictation_hotkey.clone())
        .unwrap_or_default();
    let ctx = try_use_context::<FieldDictationCtx>();

    let opt_out = dictation == Some(false);
    let eligible = is_dictatable_input("INPUT", &input_type, disabled, readonly, opt_out, &autocomplete);
    let show_inline = feature_on && eligible && ctx.is_some();

    let el_ref: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut target_id_sig = use_signal(|| Option::<u64>::None);
    use_drop(move || {
        if let (Some(c), Some(tid)) = (ctx, *target_id_sig.peek()) {
            let active_here = c.dictation.peek().listening && c.state.peek().active_target == Some(tid);
            if active_here {
                c.on_intent.call(ChatIntent::StopDictation { discard: true });
            }
        }
    });

    let (is_opening, is_recording, pending_n, err_msg, needs_model, level_bars) = if let (Some(c), Some(tid)) = (ctx, target_id_sig()) {
        let ui = c.state.read();
        let d = c.dictation.read();
        let active_here = d.listening && ui.active_target == Some(tid);
        let opening = active_here && (d.asking || !d.receiving_audio);
        let recording = active_here && d.receiving_audio;
        let pending = ui.pending_for(tid);
        let err = ui.error_for(tid).map(str::to_owned);
        let needs = d.needs_model && ui.needs_model_target == Some(tid);
        let bars = (d.level * 8.0).round() as usize;
        (opening, recording, pending, err, needs, bars)
    } else {
        (false, false, 0, None, false, 0)
    };

    let mic_state = if is_opening {
        "opening"
    } else if is_recording {
        "recording"
    } else if pending_n > 0 {
        "transcribing"
    } else {
        "idle"
    };

    let input_cls = if show_inline {
        format!("{class} w-full pr-8")
    } else {
        class
    };

    let wrap_cls = if wrapper_class.is_empty() {
        "voice-field-wrap relative w-full".to_owned()
    } else {
        format!("voice-field-wrap relative {wrapper_class}")
    };

    let mic_title = if is_recording || is_opening {
        "Stop dictating · Esc cancels".to_owned()
    } else if !dictation_on {
        "Dictation is off in Settings › Dictation".to_owned()
    } else {
        format!("Dictate into this field (or hold {} / hold Space)", hotkey.display_label())
    };

    let mic_btn_cls = if is_opening {
        "field-mic-btn absolute right-1 top-1/2 -translate-y-1/2 h-6 px-1.5 rounded-[5px] border border-yellow/60 bg-yellow/15 text-yellow inline-flex items-center gap-1 cursor-pointer transition-colors"
    } else if is_recording {
        "field-mic-btn absolute right-1 top-1/2 -translate-y-1/2 h-6 px-1.5 rounded-[5px] border border-red/60 bg-red/15 text-red inline-flex items-center gap-1 cursor-pointer transition-colors"
    } else if pending_n > 0 {
        "field-mic-btn absolute right-1 top-1/2 -translate-y-1/2 h-6 px-1.5 rounded-[5px] border border-blue/50 bg-blue/10 text-blue inline-flex items-center gap-1 cursor-pointer transition-colors"
    } else {
        "field-mic-btn absolute right-1 top-1/2 -translate-y-1/2 h-6 w-6 rounded-[5px] text-faint hover:text-fg hover:bg-raised/80 inline-flex items-center justify-center cursor-pointer transition-colors disabled:opacity-35 disabled:cursor-not-allowed"
    };

    let el_mount = el_ref.clone();
    let el_click = el_ref.clone();

    rsx! {
        div { class: "flex flex-col gap-1 min-w-0 w-full",
            div { class: "{wrap_cls}",
                input {
                    r#type: "{input_type}",
                    class: "{input_cls}",
                    placeholder: "{placeholder}",
                    maxlength: maxlength,
                    disabled: disabled,
                    readonly: readonly,
                    autocomplete: if autocomplete.is_empty() { None } else { Some(autocomplete) },
                    "aria-label": aria_label,
                    "data-dictation-inline": show_inline.then_some("yes"),
                    "data-no-dictation": opt_out.then_some("true"),
                    value: "{value}",
                    onmounted: move |e: MountedEvent| {
                        if let Some(el) = e.data().downcast::<web_sys::Element>() {
                            *el_mount.borrow_mut() = Some(el.clone());
                            if show_inline {
                                let tid = register_element(el);
                                target_id_sig.set(Some(tid));
                            }
                        }
                    },
                    oninput: move |e| oninput.call(e),
                }
                if show_inline {
                    button {
                        r#type: "button",
                        class: "{mic_btn_cls}",
                        tabindex: "-1",
                        disabled: !dictation_on && !is_recording && !is_opening,
                        title: "{mic_title}",
                        "aria-label": "{mic_title}",
                        "data-field-mic": "yes",
                        "data-state": "{mic_state}",
                        onmousedown: move |e| {
                            // Keep focus and highlighted selection inside the input while clicking the mic.
                            e.prevent_default();
                        },
                        onclick: move |e| {
                            e.stop_propagation();
                            if let (Some(c), Some(el)) = (ctx, el_click.borrow().clone()) {
                                let tid = register_element(&el);
                                target_id_sig.set(Some(tid));
                                toggle_field_mic(c, &el);
                            }
                        },
                        MicGlyph { size: 13 }
                        if is_recording {
                            span { class: "size-1.5 rounded-full bg-red animate-pulse", "data-level": "{level_bars}" }
                        } else if is_opening {
                            span { class: "size-1.5 rounded-full bg-yellow" }
                        } else if pending_n > 0 {
                            span { class: "size-1.5 rounded-full bg-blue animate-pulse" }
                        }
                    }
                }
            }
            if show_inline {
                if let Some(c) = ctx {
                    if is_opening {
                        div { class: "field-dict-status text-[11px] text-yellow flex items-center gap-1.5", "data-state": "opening",
                            span { class: "size-1.5 rounded-full bg-yellow" }
                            "Opening mic…"
                        }
                    } else if is_recording {
                        div { class: "field-dict-status text-[11px] text-red flex items-center gap-1.5", "data-state": "recording",
                            span { class: "size-1.5 rounded-full bg-red animate-pulse" }
                            "Recording… click mic to stop · Esc cancel"
                        }
                    } else if pending_n > 0 {
                        div { class: "field-dict-status text-[11px] text-blue flex items-center gap-1.5", "data-state": "transcribing",
                            span { class: "size-1.5 rounded-full bg-blue animate-pulse" }
                            if pending_n > 1 { "Transcribing ({pending_n})…" } else { "Transcribing…" }
                        }
                    } else if needs_model {
                        div { class: "field-dict-status text-[11px] text-yellow flex items-center gap-1.5", "data-state": "needs-model",
                            span { "Choose a dictation model in Settings" }
                            button {
                                r#type: "button",
                                class: "underline text-blue cursor-pointer",
                                onclick: move |_| c.on_intent.call(ChatIntent::OpenSettings { section: Some(Section::Dictation), folder: None }),
                                "Open Settings"
                            }
                        }
                    } else if let Some(err) = err_msg {
                        div { class: "field-dict-status text-[11px] text-red flex items-center gap-1.5", "data-state": "error",
                            span { class: "truncate", "{err}" }
                            button {
                                r#type: "button",
                                class: "text-muted hover:text-fg cursor-pointer shrink-0",
                                onclick: move |_| c.on_intent.call(ChatIntent::DismissFieldDictationError { target_id: target_id_sig() }),
                                "×"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Shared default-in multi-line textarea primitive with embedded voice dictation affordance.
///
/// Drop-in replacement for `textarea { ... }`: renders a compact mic control tucked cleanly
/// in the bottom-right corner alongside live Opening / Recording / Transcribing feedback.
#[component]
pub fn VoiceTextArea(
    value: String,
    oninput: EventHandler<FormEvent>,
    #[props(default)] class: String,
    #[props(default)] wrapper_class: String,
    #[props(default)] placeholder: String,
    #[props(default)] rows: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default)] readonly: bool,
    #[props(default)] aria_label: Option<String>,
    #[props(default)] dictation: Option<bool>,
) -> Element {
    let feature_on = crate::agents::on(wire::devflags::DICTATION_EVERYWHERE);
    let dictation_on = try_use_context::<crate::prefs::PrefsCtx>()
        .is_none_or(|p| p.state.read().settings.switches.dictation);
    let hotkey = try_use_context::<crate::prefs::PrefsCtx>()
        .map(|p| p.state.read().settings.dictation_hotkey.clone())
        .unwrap_or_default();
    let ctx = try_use_context::<FieldDictationCtx>();

    let opt_out = dictation == Some(false);
    let eligible = is_dictatable_input("TEXTAREA", "", disabled, readonly, opt_out, "");
    let show_inline = feature_on && eligible && ctx.is_some();

    let el_ref: Rc<RefCell<Option<web_sys::Element>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut target_id_sig = use_signal(|| Option::<u64>::None);
    use_drop(move || {
        if let (Some(c), Some(tid)) = (ctx, *target_id_sig.peek()) {
            let active_here = c.dictation.peek().listening && c.state.peek().active_target == Some(tid);
            if active_here {
                c.on_intent.call(ChatIntent::StopDictation { discard: true });
            }
        }
    });

    let (is_opening, is_recording, pending_n, err_msg, needs_model, level_bars) = if let (Some(c), Some(tid)) = (ctx, target_id_sig()) {
        let ui = c.state.read();
        let d = c.dictation.read();
        let active_here = d.listening && ui.active_target == Some(tid);
        let opening = active_here && (d.asking || !d.receiving_audio);
        let recording = active_here && d.receiving_audio;
        let pending = ui.pending_for(tid);
        let err = ui.error_for(tid).map(str::to_owned);
        let needs = d.needs_model && ui.needs_model_target == Some(tid);
        let bars = (d.level * 10.0).round() as usize;
        (opening, recording, pending, err, needs, bars)
    } else {
        (false, false, 0, None, false, 0)
    };

    let mic_state = if is_opening {
        "opening"
    } else if is_recording {
        "recording"
    } else if pending_n > 0 {
        "transcribing"
    } else {
        "idle"
    };

    let area_cls = if show_inline {
        format!("{class} w-full pr-9 pb-7")
    } else {
        class
    };

    let wrap_cls = if wrapper_class.is_empty() {
        "voice-textarea-wrap relative w-full".to_owned()
    } else {
        format!("voice-textarea-wrap relative {wrapper_class}")
    };

    let mic_title = if is_recording || is_opening {
        "Stop dictating · Esc cancels".to_owned()
    } else if !dictation_on {
        "Dictation is off in Settings › Dictation".to_owned()
    } else {
        format!("Dictate into this field (or hold {} / hold Space)", hotkey.display_label())
    };

    let mic_btn_cls = if is_opening {
        "field-mic-btn h-6 px-2 rounded-[6px] border border-yellow/60 bg-yellow/15 text-yellow inline-flex items-center gap-1.5 text-[11px] font-medium cursor-pointer shadow-sm"
    } else if is_recording {
        "field-mic-btn h-6 px-2 rounded-[6px] border border-red/60 bg-red/15 text-red inline-flex items-center gap-1.5 text-[11px] font-medium cursor-pointer shadow-sm"
    } else if pending_n > 0 {
        "field-mic-btn h-6 px-2 rounded-[6px] border border-blue/50 bg-blue/10 text-blue inline-flex items-center gap-1.5 text-[11px] font-medium cursor-pointer shadow-sm"
    } else {
        "field-mic-btn h-6 px-1.5 rounded-[6px] border border-line2/80 bg-panel/90 text-faint hover:text-fg hover:border-blue/60 inline-flex items-center gap-1 text-[10.5px] cursor-pointer transition-colors disabled:opacity-35 disabled:cursor-not-allowed"
    };

    let el_mount = el_ref.clone();
    let el_click = el_ref.clone();

    rsx! {
        div { class: "flex flex-col gap-1 min-w-0 w-full",
            div { class: "{wrap_cls}",
                textarea {
                    class: "{area_cls}",
                    placeholder: "{placeholder}",
                    rows: rows,
                    disabled: disabled,
                    readonly: readonly,
                    "aria-label": aria_label,
                    "data-dictation-inline": show_inline.then_some("yes"),
                    "data-no-dictation": opt_out.then_some("true"),
                    value: "{value}",
                    onmounted: move |e: MountedEvent| {
                        if let Some(el) = e.data().downcast::<web_sys::Element>() {
                            *el_mount.borrow_mut() = Some(el.clone());
                            if show_inline {
                                let tid = register_element(el);
                                target_id_sig.set(Some(tid));
                            }
                        }
                    },
                    oninput: move |e| oninput.call(e),
                }
                if show_inline {
                    div { class: "absolute right-2 bottom-2 flex items-center gap-1.5 z-10",
                        button {
                            r#type: "button",
                            class: "{mic_btn_cls}",
                            tabindex: "-1",
                            disabled: !dictation_on && !is_recording && !is_opening,
                            title: "{mic_title}",
                            "aria-label": "{mic_title}",
                            "data-field-mic": "yes",
                            "data-state": "{mic_state}",
                            onmousedown: move |e| {
                                e.prevent_default();
                            },
                            onclick: move |e| {
                                e.stop_propagation();
                                if let (Some(c), Some(el)) = (ctx, el_click.borrow().clone()) {
                                    let tid = register_element(&el);
                                    target_id_sig.set(Some(tid));
                                    toggle_field_mic(c, &el);
                                }
                            },
                            MicGlyph { size: 13 }
                            if is_opening {
                                span { "Opening mic…" }
                            } else if is_recording {
                                span { class: "size-1.5 rounded-full bg-red animate-pulse", "data-level": "{level_bars}" }
                                span { "Recording" }
                            } else if pending_n > 0 {
                                span { class: "size-1.5 rounded-full bg-blue animate-pulse" }
                                if pending_n > 1 {
                                    span { "Transcribing ({pending_n})…" }
                                } else {
                                    span { "Transcribing…" }
                                }
                            }
                        }
                    }
                }
            }
            if show_inline {
                if let Some(c) = ctx {
                    if needs_model {
                        div { class: "field-dict-status text-[11px] text-yellow flex items-center gap-1.5", "data-state": "needs-model",
                            span { "Choose a dictation model in Settings" }
                            button {
                                r#type: "button",
                                class: "underline text-blue cursor-pointer",
                                onclick: move |_| c.on_intent.call(ChatIntent::OpenSettings { section: Some(Section::Dictation), folder: None }),
                                "Open Settings"
                            }
                        }
                    } else if let Some(err) = err_msg {
                        div { class: "field-dict-status text-[11px] text-red flex items-center gap-1.5", "data-state": "error",
                            span { class: "truncate", "{err}" }
                            button {
                                r#type: "button",
                                class: "text-muted hover:text-fg cursor-pointer shrink-0",
                                onclick: move |_| c.on_intent.call(ChatIntent::DismissFieldDictationError { target_id: target_id_sig() }),
                                "×"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Root-mounted universal voice dictation controller & floating mic affordance (`dictation-everywhere`).
///
/// Automatically activates voice dictation (hotkey, 220 ms hold-Space, and floating mic pill)
/// for EVERY eligible non-composer `<input>` and `<textarea>` in the entire application — including
/// modals, dialogs, Settings, Roll Dialog, search bars, and same-origin embedded Pioneer App iframes —
/// with zero per-screen wiring. Yields visually to inline `VoiceTextInput` / `VoiceTextArea` controls
/// so no field ever renders duplicate mic buttons.
#[component]
pub fn UniversalDictationOverlay() -> Element {
    let feature_on = crate::agents::on(wire::devflags::DICTATION_EVERYWHERE);
    let ctx = try_use_context::<FieldDictationCtx>();
    let Some(ctx) = ctx else {
        return rsx! {};
    };

    let dictation_on = try_use_context::<crate::prefs::PrefsCtx>()
        .is_none_or(|p| p.state.read().settings.switches.dictation);
    let hotkey = try_use_context::<crate::prefs::PrefsCtx>()
        .map(|p| p.state.read().settings.dictation_hotkey.clone())
        .unwrap_or_default();
    let instant_space = try_use_context::<crate::prefs::PrefsCtx>()
        .is_none_or(|p| p.state.read().settings.dictation_instant_unfocused_space);

    let live_enabled = use_hook(|| Rc::new(Cell::new(feature_on)));
    live_enabled.set(feature_on);
    let live_dictation = use_hook(|| Rc::new(Cell::new(dictation_on)));
    live_dictation.set(dictation_on);
    let live_hotkey = use_hook(|| Rc::new(RefCell::new(hotkey.clone())));
    *live_hotkey.borrow_mut() = hotkey.clone();
    let live_instant = use_hook(|| Rc::new(Cell::new(instant_space)));
    live_instant.set(instant_space);

    let holding = use_hook(|| Rc::new(Cell::new(false)));
    let live_listening = use_hook(|| Rc::new(Cell::new(false)));
    {
        let listening_now = ctx.dictation.read().listening && ctx.state.read().active_target.is_some();
        live_listening.set(listening_now);
    }
    let mut run = use_signal(|| Option::<FieldRun>::None);

    // Register universal keyboard hook (`Ctrl + Space` / configured hotkey + `220 ms` hold-Space)
    // across all non-composer text fields.
    {
        let holding_rx = holding.clone();
        let enabled_rx = live_enabled.clone();
        let rx_coro = use_coroutine(move |mut rx: UnboundedReceiver<FieldKey>| {
            let holding_rx = holding_rx.clone();
            let enabled_rx = enabled_rx.clone();
            async move {
                use futures::StreamExt;
                let holding_fin = holding_rx.clone();
                let mut finish = move |discard: bool| {
                    run.set(None);
                    holding_fin.set(false);
                    let mut st = ctx.state;
                    let ht = st.peek().hold_talking;
                    let listening_now = ctx.dictation.peek().listening;
                    let was_holding = ht || listening_now;
                    if ht {
                        st.write().hold_talking = false;
                    }
                    if was_holding {
                        ctx.on_intent.call(ChatIntent::StopDictation { discard });
                    }
                };
                while let Some(k) = rx.next().await {
                    match k {
                        FieldKey::Lost => {
                            let active_now = ctx.state.peek().hold_talking || ctx.dictation.peek().listening;
                            if active_now {
                                finish(false);
                            } else {
                                run.set(None);
                                holding_rx.set(false);
                            }
                        }
                        FieldKey::Esc => {
                            let active_now = ctx.state.peek().hold_talking || ctx.dictation.peek().listening;
                            if active_now {
                                finish(true);
                            } else {
                                run.set(None);
                                holding_rx.set(false);
                            }
                        }
                        FieldKey::ChordStart { el, now, hotkey_label } => {
                            if !enabled_rx.get() {
                                holding_rx.set(false);
                                continue;
                            }
                            let ht = ctx.state.peek().hold_talking;
                            if ht {
                                let prior = run.peek().clone();
                                if let Some(r) = prior.filter(|r| r.ups) {
                                    let too_brief = !r.from_space_hold && (now - r.started_at) < FAST_BRIEF_TAP_MS;
                                    finish(too_brief);
                                } else {
                                    holding_rx.set(false);
                                    continue;
                                }
                            }
                            let tid = register_element(&el);
                            run.set(Some(FieldRun {
                                started_at: now,
                                downs: 1,
                                ups: false,
                                from_space_hold: false,
                            }));
                            holding_rx.set(true);
                            {
                                let mut st = ctx.state;
                                let mut w = st.write();
                                w.focused_target = Some(tid);
                                w.focused_inline = el.has_attribute(INLINE_MIC_ATTR);
                                w.focused_rect = viewport_rect_of(&el);
                                w.hold_talking = true;
                                w.release_hint = hotkey_label;
                            }
                            ctx.on_intent.call(ChatIntent::StartFieldDictation { target_id: tid });
                        }
                        FieldKey::SpaceHoldStart { el, now } => {
                            if !enabled_rx.get() {
                                holding_rx.set(false);
                                continue;
                            }
                            let tid = register_element(&el);
                            run.set(Some(FieldRun {
                                started_at: now,
                                downs: 1,
                                ups: false,
                                from_space_hold: true,
                            }));
                            holding_rx.set(true);
                            {
                                let mut st = ctx.state;
                                let mut w = st.write();
                                w.focused_target = Some(tid);
                                w.focused_inline = el.has_attribute(INLINE_MIC_ATTR);
                                w.focused_rect = viewport_rect_of(&el);
                                w.hold_talking = true;
                                w.release_hint = "Space".to_owned();
                            }
                            ctx.on_intent.call(ChatIntent::StartFieldDictation { target_id: tid });
                        }
                        FieldKey::ChordDown | FieldKey::SpaceHoldDown => {
                            let cur = run.peek().clone();
                            if let Some(mut r) = cur {
                                r.downs += 1;
                                run.set(Some(r));
                            }
                        }
                        FieldKey::ChordKeyUp | FieldKey::SpaceHoldUp => {
                            let cur = run.peek().clone();
                            let seen = cur.as_ref().map(|r| r.downs);
                            if let Some(mut r) = cur.filter(|r| !r.ups) {
                                r.ups = true;
                                run.set(Some(r));
                            }
                            let mut finish_c = finish.clone();
                            spawn(async move {
                                crate::clock::sleep_ms(FAST_RELEASE_DEBOUNCE_MS).await;
                                let cur_after = run.peek().clone();
                                if let Some(r) = cur_after {
                                    if Some(r.downs) == seen {
                                        let too_brief = !r.from_space_hold
                                            && (js_sys::Date::now() - r.started_at) < FAST_BRIEF_TAP_MS;
                                        finish_c(too_brief);
                                    }
                                }
                            });
                        }
                        FieldKey::ChordModifierUp => {
                            let too_brief = run
                                .peek()
                                .as_ref()
                                .is_some_and(|r| !r.from_space_hold && (js_sys::Date::now() - r.started_at) < FAST_BRIEF_TAP_MS);
                            let ht = ctx.state.peek().hold_talking;
                            if ht {
                                finish(too_brief);
                            } else {
                                run.set(None);
                                holding_rx.set(false);
                            }
                        }
                    }
                }
            }
        });

        let hook_id = use_hook(|| {
            hold_space::register_field_hook(FieldHook {
                enabled: live_enabled.clone(),
                dictation_on: live_dictation.clone(),
                hotkey: live_hotkey.clone(),
                instant_space: live_instant.clone(),
                holding: holding.clone(),
                listening: live_listening.clone(),
                send: Box::new(move |k| rx_coro.send(k)),
            })
        });
        use_drop(move || hold_space::unregister_field_hook(hook_id));
    }

    // Track focused non-composer fields across the document (and same-origin embedded app iframes)
    // so the floating mic pill stays anchored cleanly without per-screen wiring.
    let observer_ref: Rc<RefCell<Option<(web_sys::MutationObserver, Closure<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>)>>> =
        use_hook(|| Rc::new(RefCell::new(None)));
    {
        let observer_drop = observer_ref.clone();
        use_drop(move || {
            if let Some((obs, _cb)) = observer_drop.borrow_mut().take() {
                obs.disconnect();
            }
        });
    }
    use_hook({
        let enabled_f = live_enabled.clone();
        let observer_store = observer_ref.clone();
        move || {
            let Some(win) = web_sys::window() else { return };
            let Some(doc) = win.document() else { return };
            let mut st = ctx.state;

            let attach_doc_focus = {
                let enabled_f = enabled_f.clone();
                Rc::new(move |target_doc: &web_sys::Document| {
                    let Some(root) = target_doc.document_element() else { return };
                    if root.has_attribute("data-pioneer-focus-attached") {
                        return;
                    }
                    let _ = root.set_attribute("data-pioneer-focus-attached", "yes");

                    let en_in = enabled_f.clone();
                    let on_focusin = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                        if !en_in.get() {
                            return;
                        }
                        if let Some(el) = ev.target().and_then(|t| crate::field_dictation::as_element_cross_realm(&t)) {
                            if is_dictatable_element(&el) {
                                let tid = register_element(&el);
                                let rect = viewport_rect_of(&el);
                                let inline = el.has_attribute(INLINE_MIC_ATTR);
                                let mut w = st.write();
                                w.focused_target = Some(tid);
                                w.focused_inline = inline;
                                w.focused_rect = rect;
                            } else {
                                let mut w = st.write();
                                if w.focused_target.is_some() {
                                    w.focused_target = None;
                                    w.focused_inline = false;
                                    w.focused_rect = None;
                                }
                            }
                        }
                    });
                    let _ = target_doc.add_event_listener_with_callback_and_bool(
                        "focusin",
                        on_focusin.as_ref().unchecked_ref(),
                        true,
                    );
                    on_focusin.forget();

                    let en_out = enabled_f.clone();
                    let on_focusout = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                        if !en_out.get() {
                            return;
                        }
                        // Defer one tick so clicking the floating mic pill or switching to another
                        // input does not flicker the pill away prematurely.
                        let mut st_o = st;
                        wasm_bindgen_futures::spawn_local(async move {
                            crate::clock::sleep_ms(0).await;
                            let active = web_sys::window()
                                .and_then(|w| w.document())
                                .and_then(|d| d.active_element());
                            let still_on_field = active.as_ref().is_some_and(|a| {
                                is_dictatable_element(a)
                                    || a.tag_name() == "IFRAME"
                                    || a.closest(".universal-dictation-pill").ok().flatten().is_some()
                            });
                            if !still_on_field {
                                let mut w = st_o.write();
                                w.focused_target = None;
                                w.focused_inline = false;
                                w.focused_rect = None;
                            }
                        });
                    });
                    let _ = target_doc.add_event_listener_with_callback_and_bool(
                        "focusout",
                        on_focusout.as_ref().unchecked_ref(),
                        true,
                    );
                    on_focusout.forget();
                })
            };

            attach_doc_focus(&doc);

            // Recompute floating pill anchor rect on scroll / resize.
            let refresh_rect = {
                let enabled_r = enabled_f.clone();
                Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
                    if !enabled_r.get() {
                        return;
                    }
                    let target = st.peek().active_target.or(st.peek().focused_target);
                    let prev_rect = st.peek().focused_rect;
                    if let Some(tid) = target {
                        let rect = lookup_element(tid).and_then(|el| viewport_rect_of(&el));
                        if prev_rect != rect {
                            st.write().focused_rect = rect;
                        }
                    }
                })
            };
            let _ = doc.add_event_listener_with_callback_and_bool(
                "scroll",
                refresh_rect.as_ref().unchecked_ref(),
                true,
            );
            let _ = win.add_event_listener_with_callback(
                "resize",
                refresh_rect.as_ref().unchecked_ref(),
            );
            refresh_rect.forget();

            // Observe newly added marked Pioneer App iframes (`iframe[data-pioneer-app-frame='yes']`,
            // e.g. embedded Pioneer Hub) ONLY — never `.browser-frame` or arbitrary web iframes —
            // without scanning the full DOM on high-frequency chat token mutations.
            let is_pioneer_app_frame = |el: &web_sys::Element| -> bool {
                el.tag_name() == "IFRAME"
                    && el.get_attribute("data-pioneer-app-frame").as_deref() == Some("yes")
                    && !el.class_list().contains("browser-frame")
            };
            let hook_single_iframe = {
                let enabled_i = enabled_f.clone();
                let attach_f = attach_doc_focus.clone();
                Rc::new(move |frame: web_sys::HtmlIFrameElement| {
                    if !enabled_i.get() || !is_pioneer_app_frame(frame.as_ref()) {
                        return;
                    }
                    if let Some(subdoc) = frame.content_document() {
                        hold_space::attach_subdocument(&subdoc);
                        attach_f(&subdoc);
                    }
                    if !frame.has_attribute("data-pioneer-iframe-hook") {
                        let _ = frame.set_attribute("data-pioneer-iframe-hook", "yes");
                        let frame_c = frame.clone();
                        let attach_c = attach_f.clone();
                        let enabled_l = enabled_i.clone();
                        let on_load = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
                            if !enabled_l.get() {
                                return;
                            }
                            if let Some(subdoc) = frame_c.content_document() {
                                hold_space::attach_subdocument(&subdoc);
                                attach_c(&subdoc);
                            }
                        });
                        let _ = frame.add_event_listener_with_callback("load", on_load.as_ref().unchecked_ref());
                        on_load.forget();
                    }
                })
            };
            if enabled_f.get() {
                if let Ok(nodes) = doc.query_selector_all("iframe[data-pioneer-app-frame='yes']") {
                    for idx in 0..nodes.length() {
                        if let Some(node) = nodes.item(idx) {
                            if let Ok(frame) = node.dyn_into::<web_sys::HtmlIFrameElement>() {
                                hook_single_iframe(frame);
                            }
                        }
                    }
                }
            }
            if let Some(body) = doc.body() {
                let enabled_m = enabled_f.clone();
                let hook_m = hook_single_iframe.clone();
                let cb = Closure::<dyn FnMut(js_sys::Array, web_sys::MutationObserver)>::new(move |records: js_sys::Array, _| {
                    if !enabled_m.get() {
                        return;
                    }
                    for i in 0..records.length() {
                        let Ok(rec) = records.get(i).dyn_into::<web_sys::MutationRecord>() else { continue };
                        let added = rec.added_nodes();
                        for j in 0..added.length() {
                            let Some(node) = added.item(j) else { continue };
                            let Ok(el) = node.dyn_into::<web_sys::Element>() else { continue };
                            if is_pioneer_app_frame(&el) {
                                if let Ok(frame) = el.dyn_into::<web_sys::HtmlIFrameElement>() {
                                    hook_m(frame);
                                }
                            } else if el.child_element_count() > 0 {
                                if let Ok(frames) = el.query_selector_all("iframe[data-pioneer-app-frame='yes']") {
                                    for k in 0..frames.length() {
                                        if let Some(fn_node) = frames.item(k) {
                                            if let Ok(frame) = fn_node.dyn_into::<web_sys::HtmlIFrameElement>() {
                                                hook_m(frame);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
                if let Ok(obs) = web_sys::MutationObserver::new(cb.as_ref().unchecked_ref()) {
                    let init = web_sys::MutationObserverInit::new();
                    init.set_child_list(true);
                    init.set_subtree(true);
                    let _ = obs.observe_with_options(&body, &init);
                    *observer_store.borrow_mut() = Some((obs, cb));
                }
            }
        }
    });

    // Elapsed seconds timer while a field dictation is actively listening.
    let d_snap = ctx.dictation.read().clone();
    let ui_snap = ctx.state.read().clone();
    let active_field_listening = d_snap.listening && ui_snap.active_target.is_some();
    let mut started_at = use_hook(|| CopyValue::new(None::<f64>));
    let mut now_sig = use_signal(js_sys::Date::now);
    if active_field_listening && started_at.peek().is_none() {
        started_at.set(Some(js_sys::Date::now()));
    } else if !active_field_listening && started_at.peek().is_some() {
        started_at.set(None);
    }
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(500).await;
            if started_at.peek().is_some() {
                now_sig.set(js_sys::Date::now());
            }
        }
    });
    let elapsed = (*started_at.peek())
        .map(|s| ((now_sig() - s).max(0.0) / 1000.0) as u64)
        .unwrap_or(0);

    if !feature_on || !dictation_on {
        return rsx! {};
    }

    // Choose which non-inline field target (if any) the floating pill should anchor to.
    let pill_target = ui_snap
        .active_target
        .or(ui_snap.needs_model_target)
        .or(ui_snap.focused_target)
        .or_else(|| ui_snap.pending_by_target.keys().next().copied())
        .or_else(|| ui_snap.error_by_target.keys().next().copied());

    let Some(tid) = pill_target else {
        return rsx! {};
    };
    let Some(el) = lookup_element(tid) else {
        return rsx! {};
    };
    // Yield cleanly to inline VoiceTextInput / VoiceTextArea controls so no field shows two mics.
    if el.has_attribute(INLINE_MIC_ATTR) {
        return rsx! {};
    }
    let Some((left, top, right, bottom)) = viewport_rect_of(&el).or(ui_snap.focused_rect) else {
        return rsx! {};
    };

    let is_active = d_snap.listening && ui_snap.active_target == Some(tid);
    let is_opening = is_active && (d_snap.asking || !d_snap.receiving_audio);
    let is_recording = is_active && d_snap.receiving_audio;
    let pending_n = ui_snap.pending_for(tid);
    let err_msg = ui_snap.error_for(tid).map(str::to_owned);
    let needs_model = d_snap.needs_model && ui_snap.needs_model_target == Some(tid);
    let level_bars = (d_snap.level * 12.0).round() as usize;

    let state_attr = if is_opening {
        "opening"
    } else if is_recording {
        "recording"
    } else if pending_n > 0 {
        "transcribing"
    } else if needs_model {
        "needs-model"
    } else if err_msg.is_some() {
        "error"
    } else {
        "idle"
    };

    let vw = web_sys::window()
        .and_then(|w| w.inner_width().ok())
        .and_then(|v| v.as_f64())
        .unwrap_or(1440.0);
    let vh = web_sys::window()
        .and_then(|w| w.inner_height().ok())
        .and_then(|v| v.as_f64())
        .unwrap_or(900.0);
    let pill_top = if top >= 150.0 {
        top - 30.0
    } else {
        (bottom + 5.0).min(vh - 34.0).max(6.0)
    };
    let pill_right = (vw - right).max(8.0).min((vw - 120.0).max(8.0));
    let _ = left;

    let pill_cls = if is_opening {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-yellow/60 bg-panel/95 text-yellow shadow-lg inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap"
    } else if is_recording {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-red/60 bg-panel/95 text-red shadow-lg inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap"
    } else if pending_n > 0 {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-blue/50 bg-panel/95 text-blue shadow-lg inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap"
    } else if err_msg.is_some() {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-red/50 bg-panel/95 text-red shadow-lg inline-flex items-center gap-1.5 text-[11.5px] max-w-[360px]"
    } else if needs_model {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-yellow/60 bg-panel/95 text-yellow shadow-lg inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap"
    } else {
        "universal-dictation-pill fixed z-[9999] h-7 px-2 rounded-lg border border-line2 bg-panel/95 text-fg-dim hover:text-fg hover:border-blue/60 shadow-lg inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap"
    };

    let hotkey_kbd = hotkey.kbd_label();
    let hotkey_disp = hotkey.display_label();
    let el_btn = el.clone();

    rsx! {
        div {
            class: "{pill_cls}",
            style: "top: {pill_top:.1}px; right: {pill_right:.1}px;",
            "data-state": "{state_attr}",
            "data-target-id": "{tid}",
            onmousedown: move |e| {
                // Keep focus and highlighted selection inside the target input!
                e.prevent_default();
            },
            if needs_model {
                span { "Choose a dictation model" }
                button {
                    r#type: "button",
                    class: "underline text-blue cursor-pointer font-medium",
                    onclick: move |_| ctx.on_intent.call(ChatIntent::OpenSettings { section: Some(Section::Dictation), folder: None }),
                    "Settings"
                }
            } else if let Some(err) = err_msg {
                span { class: "truncate", "{err}" }
                button {
                    r#type: "button",
                    class: "text-muted hover:text-fg cursor-pointer shrink-0",
                    onclick: move |_| ctx.on_intent.call(ChatIntent::DismissFieldDictationError { target_id: Some(tid) }),
                    "×"
                }
            } else {
                button {
                    r#type: "button",
                    class: "universal-mic-btn inline-flex items-center gap-1.5 cursor-pointer bg-transparent border-0 p-0 text-inherit",
                    title: if is_active {
                        "Stop dictating · Esc cancels".to_owned()
                    } else {
                        format!("Dictate into this field (or hold {} / hold Space)", hotkey_disp)
                    },
                    onclick: move |e| {
                        e.stop_propagation();
                        toggle_field_mic(ctx, &el_btn);
                    },
                    MicGlyph { size: 13 }
                    if is_opening {
                        span { class: "size-1.5 rounded-full bg-yellow" }
                        span { "Opening mic…" }
                    } else if is_recording {
                        span { class: "size-1.5 rounded-full bg-red animate-pulse" }
                        span { "Recording {elapsed / 60}:{elapsed % 60:02}" }
                        span { class: "mic-level flex items-end gap-[2px] h-3",
                            for i in 0..5usize {
                                span {
                                    key: "{i}",
                                    class: if i * 2 < level_bars { "w-[2.5px] bg-red rounded-sm" } else { "w-[2.5px] bg-red/25 rounded-sm" },
                                    style: "height: {4 + i * 2}px",
                                }
                            }
                        }
                    } else if pending_n > 0 {
                        span { class: "size-1.5 rounded-full bg-blue animate-pulse" }
                        if pending_n > 1 {
                            span { "Transcribing ({pending_n})…" }
                        } else {
                            span { "Transcribing…" }
                        }
                    } else {
                        span { class: "kbd", "{hotkey_kbd}" }
                    }
                }
            }
        }
    }
}
