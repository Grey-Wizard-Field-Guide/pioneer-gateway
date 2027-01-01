//! Universal default-in voice dictation for every non-composer text input and textarea
//! across Pioneer (Agent Create/Edit, modals, dialogs, settings, and embedded apps).
//!
//! Pure state machine (`is_dictatable_input`, `FieldDictationQueues`, `clamp_for_maxlength`,
//! rapid-follow-up hotkey helpers) runs natively in unit tests; the DOM target registry and
//! event bridge (`register_element`, `read_field_anchor`, `write_field_value`) keep Dioxus
//! controlled signals and caret/selection positions in sync without per-screen wiring.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};

use dioxus::prelude::*;
use wasm_bindgen::JsCast;

use crate::dictation_queue::{
    DictationAnchor, DrainEvent, JobState, StartOutcome, clamp_char_boundary,
    splice_or_append_with_caret, splice_range, utf16_to_byte_offset,
};

/// Attribute stamped on every DOM `<input>` / `<textarea>` tracked by universal field dictation.
pub const TARGET_ID_ATTR: &str = "data-pioneer-dict-id";

/// Attribute stamped on main chat composers so they stay on the dedicated session-draft pipeline.
pub const COMPOSER_INPUT_ATTR: &str = "data-composer-input";

/// Attribute stamped by shared inline primitives (`VoiceTextInput` / `VoiceTextArea`) so the
/// global floating mic pill yields to the inline mic button (never showing duplicate mics).
pub const INLINE_MIC_ATTR: &str = "data-dictation-inline";

/// Explicit opt-out attribute (`data-no-dictation="true"` or `data-dictation="off"`) for
/// sensitive secret/token fields where voice dictation must never activate.
pub const NO_DICTATION_ATTR: &str = "data-no-dictation";

/// Pure eligibility predicate for default-in voice dictation on a text control.
///
/// - Allows `<textarea>` and text-like `<input>` types (`""`, `"text"`, `"search"`, `"url"`,
///   `"email"`, `"tel"`).
/// - Refuses `password`, `hidden`, `checkbox`, `radio`, `range`, `number`, `file`, `date`,
///   `time`, `color`, `submit`, `button`, `reset`, `image`, `disabled`, `readOnly`, explicit
///   opt-out (`data-no-dictation="true"` / `data-dictation="off"`), and sensitive `autocomplete`
///   tokens (`current-password`, `new-password`, `one-time-code`).
pub fn is_dictatable_input(
    tag_upper: &str,
    input_type: &str,
    disabled: bool,
    read_only: bool,
    opt_out: bool,
    autocomplete: &str,
) -> bool {
    if disabled || read_only || opt_out {
        return false;
    }
    let ac = autocomplete.trim().to_ascii_lowercase();
    if ac.split_whitespace().any(|tok| {
        matches!(tok, "current-password" | "new-password" | "one-time-code")
    }) {
        return false;
    }
    match tag_upper {
        "TEXTAREA" => true,
        "INPUT" => {
            let t = input_type.trim().to_ascii_lowercase();
            matches!(t.as_str(), "" | "text" | "search" | "url" | "email" | "tel")
        }
        _ => false,
    }
}

/// Clamp `text` and UTF-8 byte offsets `(caret_byte, sel_end)` to an optional HTML `maxlength`
/// (measured in UTF-16 code units, matching the HTML living standard).
pub fn clamp_for_maxlength(
    text: &str,
    max_utf16: Option<usize>,
    caret_byte: usize,
    sel_end: usize,
) -> (String, usize, usize) {
    let Some(limit) = max_utf16 else {
        let s = clamp_char_boundary(text, caret_byte);
        let e = clamp_char_boundary(text, sel_end).max(s);
        return (text.to_owned(), s, e);
    };
    let mut units = 0usize;
    let mut cut = text.len();
    for (idx, ch) in text.char_indices() {
        let w = ch.len_utf16();
        if units + w > limit {
            cut = idx;
            break;
        }
        units += w;
    }
    let out = text[..cut].to_owned();
    let s = clamp_char_boundary(&out, caret_byte.min(out.len()));
    let e = clamp_char_boundary(&out, sel_end.min(out.len())).max(s);
    (out, s, e)
}

/// Decide whether releasing the hotkey modifier should arm `swallow_trailing_space`.
///
/// Only arm when the hotkey's main key is `Space` AND `Space` has NOT already been released
/// (`!main_key_up`). Normal `Space`-then-`Ctrl` releases within the 40 ms debounce window must
/// NEVER arm `swallow_trailing_space`, which would otherwise eat rapid follow-up `Ctrl + Space`
/// presses for up to 1.2 s.
pub fn should_arm_trailing_space_swallow(hotkey_code: &str, main_key_up: bool) -> bool {
    hotkey_code == "Space" && !main_key_up
}

/// Decide whether an incoming `Space` keyboard event should be swallowed as a trailing repeat
/// after a modifier-first release.
///
/// Modified hotkey presses (e.g., rapid follow-up `Ctrl + Space`) must NEVER be swallowed.
pub fn should_swallow_trailing_space_event(
    is_space: bool,
    down: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    matches_configured_hotkey: bool,
) -> bool {
    if !is_space {
        return false;
    }
    if down && (matches_configured_hotkey || ctrl || alt || shift || meta) {
        return false;
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FieldJob {
    id: u32,
    target_id: u64,
    state: JobState,
    base: Option<DictationAnchor>,
    live_active: bool,
    interim_applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldFrameOutcome {
    pub target_id: Option<u64>,
    pub is_live_interim: bool,
    pub live_anchor: Option<DictationAnchor>,
    pub drained: Vec<DrainEvent>,
}

/// Per-field FIFO queue of voice dictation jobs (`main.rs` is the sole final committer).
///
/// Mirrors [`crate::dictation_queue::DictationQueues`] keyed by DOM target ID (`u64`), so rapid
/// back-to-back dictation clips into the same field commit in strict FIFO order and dictating
/// into field A then immediately dictating into field B lands each clip in its own field.
#[derive(Debug, Default)]
pub struct FieldDictationQueues {
    queues: HashMap<u64, VecDeque<FieldJob>>,
    id_to_target: HashMap<u32, u64>,
}

impl FieldDictationQueues {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_job(
        &mut self,
        id: u32,
        target_id: u64,
        base: Option<DictationAnchor>,
    ) -> StartOutcome {
        let mut outcome = StartOutcome::default();
        let q = self.queues.entry(target_id).or_default();
        let has_prior = !q.is_empty();
        for prev in q.iter_mut() {
            if prev.interim_applied {
                if let Some(anc) = prev.base.take() {
                    outcome.revert_draft_to = Some(anc);
                }
                prev.interim_applied = false;
            } else {
                prev.base = None;
            }
            prev.live_active = false;
        }
        let job_base = if has_prior { None } else { base };
        q.push_back(FieldJob {
            id,
            target_id,
            state: JobState::Recording,
            base: job_base,
            live_active: !has_prior,
            interim_applied: false,
        });
        self.id_to_target.insert(id, target_id);
        outcome
    }

    pub fn stop_recording(
        &mut self,
        id: u32,
        discard: bool,
    ) -> (Option<u64>, Option<DictationAnchor>, Vec<DrainEvent>) {
        if discard {
            return self.abort_job_with_revert(id);
        }
        let Some(&tid) = self.id_to_target.get(&id) else {
            return (None, None, Vec::new());
        };
        if let Some(q) = self.queues.get_mut(&tid) {
            if let Some(job) = q.iter_mut().find(|j| j.id == id) {
                if job.state == JobState::Recording {
                    job.state = JobState::Transcribing;
                }
            }
        }
        let drained = self.drain_target(tid);
        (Some(tid), None, drained)
    }

    pub fn abort_job(&mut self, id: u32) -> (Option<u64>, Vec<DrainEvent>) {
        let (tid, _, drained) = self.abort_job_with_revert(id);
        (tid, drained)
    }

    pub fn abort_job_with_revert(
        &mut self,
        id: u32,
    ) -> (Option<u64>, Option<DictationAnchor>, Vec<DrainEvent>) {
        let Some(tid) = self.id_to_target.remove(&id) else {
            return (None, None, Vec::new());
        };
        let mut revert = None;
        if let Some(q) = self.queues.get_mut(&tid) {
            if let Some(job) = q.iter().find(|j| j.id == id) {
                if job.interim_applied {
                    revert = job.base.clone();
                }
            }
            q.retain(|j| j.id != id);
            if q.is_empty() {
                self.queues.remove(&tid);
                return (Some(tid), revert, Vec::new());
            }
        }
        let drained = self.drain_target(tid);
        (Some(tid), revert, drained)
    }

    pub fn on_host_frame(
        &mut self,
        id: u32,
        text: String,
        done: bool,
        error: Option<String>,
    ) -> FieldFrameOutcome {
        let Some(&tid) = self.id_to_target.get(&id) else {
            return FieldFrameOutcome::default();
        };
        let mut is_live_interim = false;
        let mut live_anchor = None;
        if let Some(q) = self.queues.get_mut(&tid) {
            if let Some(job) = q.iter_mut().find(|j| j.id == id) {
                if let Some(err) = error {
                    job.state = JobState::Failed(err);
                } else if done {
                    job.state = JobState::Ready(text);
                } else if job.state == JobState::Recording && job.live_active {
                    if !text.is_empty() {
                        job.interim_applied = true;
                        live_anchor = job.base.clone();
                    }
                    is_live_interim = true;
                }
            }
        }
        let drained = if done || !is_live_interim {
            self.drain_target(tid)
        } else {
            Vec::new()
        };
        FieldFrameOutcome { target_id: Some(tid), is_live_interim, live_anchor, drained }
    }

    pub fn drain_target(&mut self, target_id: u64) -> Vec<DrainEvent> {
        let mut out = Vec::new();
        let mut remove_empty = false;
        if let Some(q) = self.queues.get_mut(&target_id) {
            while let Some(front) = q.front() {
                match &front.state {
                    JobState::Ready(_) | JobState::Failed(_) => {
                        let job = q.pop_front().expect("front exists");
                        self.id_to_target.remove(&job.id);
                        match job.state {
                            JobState::Ready(text) => {
                                out.push(DrainEvent::Commit {
                                    id: job.id,
                                    text,
                                    base: job.base,
                                    interim_applied: job.interim_applied,
                                });
                            }
                            JobState::Failed(error) => {
                                out.push(DrainEvent::Failed {
                                    id: job.id,
                                    error,
                                    base: job.base,
                                    interim_applied: job.interim_applied,
                                });
                            }
                            _ => unreachable!(),
                        }
                    }
                    JobState::Recording | JobState::Transcribing => break,
                }
            }
            remove_empty = q.is_empty();
        }
        if remove_empty {
            self.queues.remove(&target_id);
        }
        out
    }

    pub fn on_link_closed(&mut self) -> Vec<u64> {
        let tids: Vec<u64> = self.queues.keys().copied().collect();
        self.queues.clear();
        self.id_to_target.clear();
        tids
    }

    pub fn pending_for(&self, target_id: u64) -> usize {
        self.queues
            .get(&target_id)
            .map(|q| {
                q.iter()
                    .filter(|j| matches!(j.state, JobState::Transcribing | JobState::Ready(_)))
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn contains(&self, id: u32) -> bool {
        self.id_to_target.contains_key(&id)
    }

    pub fn target_of(&self, id: u32) -> Option<u64> {
        self.id_to_target.get(&id).copied()
    }
}

/// Reactive UI snapshot for universal field dictation, shared across `<UniversalDictationOverlay />`
/// and inline `<VoiceTextInput>` / `<VoiceTextArea>` primitives via [`FieldDictationCtx`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FieldDictationUiState {
    /// Currently focused eligible non-composer field target ID, if any.
    pub focused_target: Option<u64>,
    /// True when the currently focused field renders its own inline mic button.
    pub focused_inline: bool,
    /// Bounding rect `(left, top, right, bottom)` in viewport CSS px for floating pill positioning.
    pub focused_rect: Option<(f64, f64, f64, f64)>,
    /// Field target currently recording (mic open), if any.
    pub active_target: Option<u64>,
    /// Active field's generation ID.
    pub active_generation: u32,
    /// Whether the active field dictation was started via keyboard hold (push-to-talk).
    pub hold_talking: bool,
    /// Release hint label (`"Ctrl Space"` or `"Space"`) while `hold_talking` is true.
    pub release_hint: String,
    /// Count of in-flight `Transcribing` / queued clips per target field.
    pub pending_by_target: HashMap<u64, usize>,
    /// Latest dictation error per target field.
    pub error_by_target: HashMap<u64, String>,
    /// Global "choose a dictation model" notice triggered from a non-composer field.
    pub needs_model_target: Option<u64>,
    /// Monotonic counter bumped on every field commit/revert so tests and overlays can observe.
    pub commit_seq: u64,
}

impl FieldDictationUiState {
    pub fn pending_for(&self, target_id: u64) -> usize {
        self.pending_by_target.get(&target_id).copied().unwrap_or(0)
    }

    pub fn error_for(&self, target_id: u64) -> Option<&str> {
        self.error_by_target.get(&target_id).map(String::as_str)
    }
}

/// Dioxus context provided at app root so any input primitive or overlay can read and trigger
/// universal field dictation cleanly.
#[derive(Clone, Copy)]
pub struct FieldDictationCtx {
    pub state: Signal<FieldDictationUiState>,
    pub dictation: ReadSignal<crate::model::Dictation>,
    pub on_intent: EventHandler<crate::model::ChatIntent>,
}

thread_local! {
    static NEXT_TARGET_ID: Cell<u64> = const { Cell::new(1) };
    static TARGET_ELEMENTS: RefCell<HashMap<u64, web_sys::Element>> = RefCell::new(HashMap::new());
}

/// Convert an `EventTarget` to a `web_sys::Element` safely across same-origin iframe realms
/// (where `target instanceof topWindow.Element` is `false` even for real DOM elements).
pub fn as_element_cross_realm(target: &web_sys::EventTarget) -> Option<web_sys::Element> {
    let node_type = js_sys::Reflect::get(target, &wasm_bindgen::JsValue::from_str("nodeType"))
        .ok()
        .and_then(|v| v.as_f64());
    if node_type == Some(1.0) {
        Some(target.clone().unchecked_into::<web_sys::Element>())
    } else {
        None
    }
}

enum TextControlRef<'a> {
    Input(&'a web_sys::HtmlInputElement),
    TextArea(&'a web_sys::HtmlTextAreaElement),
}

fn is_html_namespace(el: &web_sys::Element) -> bool {
    match el.namespace_uri() {
        None => true,
        Some(ns) => ns == "http://www.w3.org/1999/xhtml",
    }
}

/// Narrow `el` to an HTML `<input>` or `<textarea>` safely across same-origin iframe realms
/// (where `dyn_ref::<HtmlInputElement>()` fails because the prototype belongs to the iframe's window).
fn as_text_control(el: &web_sys::Element) -> Option<TextControlRef<'_>> {
    if !is_html_namespace(el) {
        return None;
    }
    match el.tag_name().to_ascii_uppercase().as_str() {
        "INPUT" => Some(TextControlRef::Input(el.unchecked_ref::<web_sys::HtmlInputElement>())),
        "TEXTAREA" => Some(TextControlRef::TextArea(el.unchecked_ref::<web_sys::HtmlTextAreaElement>())),
        _ => None,
    }
}

/// Return true if `el` is an eligible non-composer text input or textarea for default-in dictation.
pub fn is_dictatable_element(el: &web_sys::Element) -> bool {
    if el.has_attribute(COMPOSER_INPUT_ATTR) {
        return false;
    }
    let Some(ctrl) = as_text_control(el) else {
        return false;
    };
    let opt_out = el.get_attribute(NO_DICTATION_ATTR).is_some_and(|v| v != "false")
        || el.get_attribute("data-dictation").is_some_and(|v| v.eq_ignore_ascii_case("off"))
        || el
            .closest("[data-no-dictation='true'], [data-dictation='off']")
            .ok()
            .flatten()
            .is_some();
    let autocomplete = el.get_attribute("autocomplete").unwrap_or_default();
    match ctrl {
        TextControlRef::Input(inp) => is_dictatable_input(
            "INPUT",
            &inp.type_(),
            inp.disabled(),
            inp.read_only(),
            opt_out,
            &autocomplete,
        ),
        TextControlRef::TextArea(ta) => is_dictatable_input(
            "TEXTAREA",
            "",
            ta.disabled(),
            ta.read_only(),
            opt_out,
            &autocomplete,
        ),
    }
}

/// Assign (or retrieve) a stable numeric ID for DOM element `el`, storing a handle in the local
/// element registry and pruning disconnected stale entries periodically.
pub fn register_element(el: &web_sys::Element) -> u64 {
    if let Some(existing) = el
        .get_attribute(TARGET_ID_ATTR)
        .and_then(|s| s.parse::<u64>().ok())
    {
        TARGET_ELEMENTS.with(|m| {
            m.borrow_mut().insert(existing, el.clone());
        });
        return existing;
    }
    let id = NEXT_TARGET_ID.with(|n| {
        let v = n.get();
        n.set(v.wrapping_add(1).max(1));
        v
    });
    let _ = el.set_attribute(TARGET_ID_ATTR, &id.to_string());
    TARGET_ELEMENTS.with(|m| {
        let mut map = m.borrow_mut();
        if map.len() > 256 {
            map.retain(|_, e| e.is_connected());
        }
        map.insert(id, el.clone());
    });
    id
}

/// Look up a registered DOM element by `target_id` (only if still connected to its document).
pub fn lookup_element(target_id: u64) -> Option<web_sys::Element> {
    TARGET_ELEMENTS.with(|m| {
        m.borrow()
            .get(&target_id)
            .filter(|e| e.is_connected())
            .cloned()
    })
}

/// Return the bounding viewport rect `(left, top, right, bottom)` for `el`, taking same-origin
/// iframe offsets into account if `el` lives inside an embedded Pioneer App iframe.
pub fn viewport_rect_of(el: &web_sys::Element) -> Option<(f64, f64, f64, f64)> {
    if !el.is_connected() {
        return None;
    }
    let r = el.get_bounding_client_rect();
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return None;
    }
    let mut left = r.left();
    let mut top = r.top();
    let mut right = r.right();
    let mut bottom = r.bottom();
    if let Some(doc) = el.owner_document() {
        if let Some(win) = doc.default_view() {
            if let Ok(Some(frame_el)) = win.frame_element() {
                let fr = frame_el.get_bounding_client_rect();
                left += fr.left();
                right += fr.left();
                top += fr.top();
                bottom += fr.top();
            }
        }
    }
    Some((left, top, right, bottom))
}

/// Read the current text value of an `<input>` or `<textarea>`.
pub fn read_field_value(el: &web_sys::Element) -> Option<String> {
    match as_text_control(el)? {
        TextControlRef::Input(inp) => Some(inp.value()),
        TextControlRef::TextArea(ta) => Some(ta.value()),
    }
}

/// Read optional HTML `maxlength` (> 0) from an `<input>` or `<textarea>`.
pub fn read_field_maxlength(el: &web_sys::Element) -> Option<usize> {
    let raw = match as_text_control(el)? {
        TextControlRef::Input(inp) => inp.max_length(),
        TextControlRef::TextArea(ta) => ta.max_length(),
    };
    (raw >= 0).then_some(raw as usize)
}

/// Capture a [`DictationAnchor`] (current value + UTF-8 byte selection `[start..end]`) from `el`.
pub fn read_field_anchor(el: &web_sys::Element) -> Option<DictationAnchor> {
    let (orig, start_u, end_u) = match as_text_control(el)? {
        TextControlRef::Input(inp) => (
            inp.value(),
            inp.selection_start().ok().flatten(),
            inp.selection_end().ok().flatten(),
        ),
        TextControlRef::TextArea(ta) => (
            ta.value(),
            ta.selection_start().ok().flatten(),
            ta.selection_end().ok().flatten(),
        ),
    };
    let (s, e) = match (start_u, end_u) {
        (Some(s), Some(e)) => (
            utf16_to_byte_offset(&orig, s as usize),
            utf16_to_byte_offset(&orig, e as usize),
        ),
        (Some(s), None) => {
            let b = utf16_to_byte_offset(&orig, s as usize);
            (b, b)
        }
        _ => (orig.len(), orig.len()),
    };
    Some(DictationAnchor::range(orig, s, e))
}

/// Write `text` into DOM element `el`, dispatch a bubbling `input` event so Dioxus (or any web
/// framework / embedded Pioneer App) syncs its reactive state immediately, and place the caret /
/// selection cleanly at `[start_byte..end_byte]` (surviving controlled-value re-renders).
///
/// Re-checks [`is_dictatable_element`] at write time so a field that became `password`, `disabled`,
/// `readOnly`, or opted out while transcription was in flight is never written to. Returns `true`
/// if the write succeeded, `false` if refused.
pub fn write_field_value(
    el: &web_sys::Element,
    text: &str,
    start_byte: usize,
    end_byte: usize,
    insert_data: Option<&str>,
) -> bool {
    if !el.is_connected() || !is_dictatable_element(el) {
        return false;
    }
    let max_len = read_field_maxlength(el);
    let (clamped, s, e) = clamp_for_maxlength(text, max_len, start_byte, end_byte);
    let u_start = clamped[..s].encode_utf16().count() as u32;
    let u_end = clamped[..e].encode_utf16().count() as u32;
    let was_focused = el
        .owner_document()
        .and_then(|d| d.active_element())
        .is_some_and(|a| {
            let n1: &web_sys::Node = a.as_ref();
            let n2: &web_sys::Node = el.as_ref();
            n1 == n2
        });

    match as_text_control(el) {
        Some(TextControlRef::Input(inp)) => {
            inp.set_value(&clamped);
            if was_focused {
                let _ = inp.set_selection_range(u_start, u_end);
            }
        }
        Some(TextControlRef::TextArea(ta)) => {
            ta.set_value(&clamped);
            if was_focused {
                let _ = ta.set_selection_range(u_start, u_end);
            }
        }
        None => return false,
    }

    // Dispatch a real bubbling InputEvent so Dioxus `oninput` and embedded Pioneer Apps sync state.
    let init = web_sys::InputEventInit::new();
    init.set_bubbles(true);
    init.set_composed(true);
    init.set_input_type("insertText");
    if let Some(d) = insert_data {
        init.set_data(Some(d));
    }
    if let Ok(ev) = web_sys::InputEvent::new_with_event_init_dict("input", &init) {
        let _ = el.dispatch_event(&ev);
    } else {
        let ev_init = web_sys::EventInit::new();
        ev_init.set_bubbles(true);
        if let Ok(ev) = web_sys::Event::new_with_event_init_dict("input", &ev_init) {
            let _ = el.dispatch_event(&ev);
        }
    }

    // Re-apply selection after Dioxus's controlled `value` patch runs on the next tick so
    // mid-string dictation leaves the caret immediately after the dictated words.
    if was_focused {
        let el_after = el.clone();
        let expected = clamped.clone();
        wasm_bindgen_futures::spawn_local(async move {
            crate::clock::sleep_ms(0).await;
            if !el_after.is_connected() || !is_dictatable_element(&el_after) {
                return;
            }
            let still_focused = el_after
                .owner_document()
                .and_then(|d| d.active_element())
                .is_some_and(|a| {
                    let n1: &web_sys::Node = a.as_ref();
                    let n2: &web_sys::Node = el_after.as_ref();
                    n1 == n2
                });
            if !still_focused {
                return;
            }
            match as_text_control(&el_after) {
                Some(TextControlRef::Input(inp)) => {
                    if inp.value() == expected {
                        let _ = inp.set_selection_range(u_start, u_end);
                    }
                }
                Some(TextControlRef::TextArea(ta)) => {
                    if ta.value() == expected {
                        let _ = ta.set_selection_range(u_start, u_end);
                    }
                }
                None => {}
            }
        });
    }
    true
}

/// Apply live interim dictation preview directly into DOM field `target_id`.
pub fn apply_field_interim(target_id: u64, anc: &DictationAnchor, live_text: &str) {
    let Some(el) = lookup_element(target_id) else {
        return;
    };
    let (next_text, next_caret) = splice_range(&anc.orig, anc.start, anc.end, live_text);
    let _ = write_field_value(&el, &next_text, next_caret, next_caret, Some(live_text));
}

/// Revert a discarded or superseded live interim preview back to `anc`.
pub fn revert_field_to_anchor(target_id: u64, anc: &DictationAnchor) {
    let Some(el) = lookup_element(target_id) else {
        return;
    };
    let _ = write_field_value(&el, &anc.orig, anc.start, anc.end, None);
}

/// Apply drained FIFO commits and failures to DOM field `target_id` and update `ui_state`.
pub fn apply_field_drain(
    target_id: u64,
    drained: Vec<DrainEvent>,
    pending: usize,
    mut ui: Signal<FieldDictationUiState>,
) {
    let mut err_msg: Option<String> = None;
    let mut had_commit = false;
    for ev in drained {
        match ev {
            DrainEvent::Commit { text, base, interim_applied, .. } => {
                if let Some(el) = lookup_element(target_id) {
                    if !is_dictatable_element(&el) {
                        err_msg = Some("Field is no longer editable".into());
                        continue;
                    }
                    let current = read_field_value(&el).unwrap_or_default();
                    let res = splice_or_append_with_caret(
                        &current,
                        &text,
                        base.as_ref(),
                        interim_applied,
                    );
                    if write_field_value(
                        &el,
                        &res.text,
                        res.caret_byte,
                        res.selection_end,
                        Some(&text),
                    ) {
                        had_commit = true;
                        err_msg = None;
                    } else {
                        err_msg = Some("Field is no longer editable".into());
                    }
                }
            }
            DrainEvent::Failed { error, base, interim_applied, .. } => {
                if interim_applied {
                    if let Some(anc) = base {
                        revert_field_to_anchor(target_id, &anc);
                    }
                }
                err_msg = Some(error);
            }
        }
    }
    let mut w = ui.write();
    if pending == 0 {
        w.pending_by_target.remove(&target_id);
    } else {
        w.pending_by_target.insert(target_id, pending);
    }
    if let Some(e) = err_msg {
        w.error_by_target.insert(target_id, e);
    } else if had_commit {
        w.error_by_target.remove(&target_id);
    }
    if had_commit {
        w.commit_seq = w.commit_seq.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_allows_text_fields_and_blocks_passwords_and_opt_outs() {
        assert!(is_dictatable_input("TEXTAREA", "", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "text", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "search", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "url", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "email", false, false, false, ""));
        assert!(is_dictatable_input("INPUT", "tel", false, false, false, ""));

        // Sensitive and non-text fields are strictly excluded.
        assert!(!is_dictatable_input("INPUT", "password", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "checkbox", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "radio", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "range", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "number", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "file", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "hidden", false, false, false, ""));
        assert!(!is_dictatable_input("SELECT", "", false, false, false, ""));
        assert!(!is_dictatable_input("BUTTON", "", false, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "text", true, false, false, ""));
        assert!(!is_dictatable_input("INPUT", "text", false, true, false, ""));
        assert!(!is_dictatable_input("TEXTAREA", "", false, false, true, ""));
        assert!(!is_dictatable_input("INPUT", "text", false, false, false, "current-password"));
        assert!(!is_dictatable_input("INPUT", "text", false, false, false, "new-password"));
        assert!(!is_dictatable_input("INPUT", "text", false, false, false, "one-time-code"));
    }

    #[test]
    fn clamp_for_maxlength_respects_utf16_and_char_boundaries() {
        let (out, s, e) = clamp_for_maxlength("hello world", Some(5), 11, 11);
        assert_eq!(out, "hello");
        assert_eq!((s, e), (5, 5));

        // Emoji takes 2 UTF-16 code units; limit of 2 fits "a" (1 unit) without splitting emoji.
        let (out2, s2, e2) = clamp_for_maxlength("a🚀b", Some(2), 5, 5);
        assert_eq!(out2, "a");
        assert_eq!((s2, e2), (1, 1));
    }

    #[test]
    fn rapid_follow_up_hotkey_helpers_never_eat_ctrl_space_or_normal_release() {
        // Normal Space-up then Ctrl-up must NOT arm trailing-space swallow.
        assert!(!should_arm_trailing_space_swallow("Space", true));
        // Modifier-first release (Ctrl-up while Space still held) DOES arm swallow.
        assert!(should_arm_trailing_space_swallow("Space", false));
        // Non-Space hotkey never arms Space swallow.
        assert!(!should_arm_trailing_space_swallow("AltRight", false));

        // While swallow is armed: bare Space repeat IS swallowed,
        assert!(should_swallow_trailing_space_event(true, true, false, false, false, false, false));
        // ...but a rapid follow-up Ctrl + Space is NEVER swallowed!
        assert!(!should_swallow_trailing_space_event(true, true, true, false, false, false, true));
        assert!(!should_swallow_trailing_space_event(true, true, true, false, false, false, false));
    }

    #[test]
    fn field_queue_commits_out_of_order_clips_in_strict_fifo_and_isolates_fields() {
        let mut q = FieldDictationQueues::new();
        let field_a = 101u64;
        let field_b = 102u64;

        // Dictate two rapid clips into field A (e.g. Core Mission) and one into field B (Standing Rules).
        q.start_job(1, field_a, Some(DictationAnchor::caret("Own".into(), 3)));
        assert!(q.stop_recording(1, false).2.is_empty());
        q.start_job(2, field_a, Some(DictationAnchor::caret("Own".into(), 3)));
        assert!(q.stop_recording(2, false).2.is_empty());
        q.start_job(3, field_b, Some(DictationAnchor::caret(String::new(), 0)));
        assert!(q.stop_recording(3, false).2.is_empty());

        // Clip 2 returns before Clip 1 -> must wait in FIFO order!
        let r2 = q.on_host_frame(2, "and verify releases".into(), true, None);
        assert!(r2.drained.is_empty());
        assert_eq!(q.pending_for(field_a), 2);

        // Field B finishes independently right away without blocking on Field A!
        let r3 = q.on_host_frame(3, "Never touch prod".into(), true, None);
        assert_eq!(r3.target_id, Some(field_b));
        assert_eq!(r3.drained.len(), 1);
        assert_eq!(q.pending_for(field_b), 0);

        // Clip 1 finishes -> drains 1 then 2 in strict spoken order!
        let r1 = q.on_host_frame(1, "the build pipeline".into(), true, None);
        assert_eq!(r1.target_id, Some(field_a));
        assert_eq!(r1.drained.len(), 2);
        let mut val_a = "Own".to_owned();
        for ev in r1.drained {
            if let DrainEvent::Commit { text, base, interim_applied, .. } = ev {
                val_a = splice_or_append_with_caret(&val_a, &text, base.as_ref(), interim_applied).text;
            }
        }
        assert_eq!(val_a, "Own the build pipeline and verify releases");
        assert_eq!(q.pending_for(field_a), 0);
    }

    #[test]
    fn field_queue_discard_reverts_only_active_clip_without_cancelling_prior_transcribing() {
        let mut q = FieldDictationQueues::new();
        let field = 55u64;
        q.start_job(1, field, Some(DictationAnchor::caret("Init".into(), 4)));
        assert!(q.stop_recording(1, false).2.is_empty());

        q.start_job(2, field, None);
        let (tid, _, drained) = q.stop_recording(2, true);
        assert_eq!(tid, Some(field));
        assert!(drained.is_empty());
        assert_eq!(q.pending_for(field), 1);

        let r1 = q.on_host_frame(1, "mission".into(), true, None);
        assert_eq!(r1.drained.len(), 1);
    }
}
