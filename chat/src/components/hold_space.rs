//! Page-wide keyboard capture for voice dictation push-to-talk ( &
//!  / `dictation-fast-start`).
//!
//! One capture-phase listener serves the whole page (never O(N) listeners per composer).
//! - When `dictation-fast-start` is OFF: exact legacy hold-Space-over-pane behavior.
//! - When `dictation-fast-start` is ON:
//!   - **Trigger A (configured push-to-talk shortcut, default `Ctrl + Space`):** `0 ms` hold delay
//!     both inside `<textarea>` (zero stray spaces) and outside text boxes (focused live pane,
//!     falling back to pane under pointer). Matched strictly on `KeyboardEvent.code` so Linux XKB
//!     `AltRight` (`AltGraph`) works across layouts. Modifier-first release stops cleanly and sets
//!     `swallow_trailing_space` until `Space` is genuinely released (always reset on `window.blur`,
//!  `visibilitychange`, and `Escape` —).
//!   - **Trigger B (opt-out instant bare `Space` when unfocused):** `0 ms` hold delay over a live
//!     chat pane when not inside editable inputs, interactive buttons/links/ARIA controls,
//!     `[data-takes-space]`, dialogs/menus, Studio Floor, or shielded display. Completely bypassed when
//!  `dictation_instant_unfocused_space` is toggled OFF.
//!  - **Shortcut recorder isolation:** while `Settings › Dictation` is
//!     recording a new shortcut, `is_recording_hotkey()` suppresses all live push-to-talk triggers.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wire::DictationHotkey;

/// A keyboard event handed from the page listener to a composer.
pub(super) enum DocKey {
    /// Legacy hold-Space keydown (Flag OFF).
    Down(f64),
    /// Legacy hold-Space keyup (Flag OFF).
    Up,
    /// `dictation-fast-start` Trigger A: configured hotkey pressed (`0 ms` start).
    ChordStart { now: f64, in_box: bool },
    /// `dictation-fast-start` Trigger A: main key repeat keydown while holding chord.
    ChordDown(f64),
    /// `dictation-fast-start` Trigger A: main key `keyup` (debounced 40 ms for Wayland repeats).
    ChordKeyUp,
    /// `dictation-fast-start` Trigger A: modifier released before main key (immediate clean stop).
    ChordModifierUp,
    /// `dictation-fast-start` Trigger B: unfocused bare `Space` pressed (`0 ms` start).
    InstantSpaceStart(f64),
    /// `dictation-fast-start` Trigger B: unfocused bare `Space` repeat keydown.
    InstantSpaceDown(f64),
    /// `dictation-fast-start` Trigger B: unfocused bare `Space` `keyup` (debounced 40 ms).
    InstantSpaceUp,
    /// `Escape`: cancel and discard active dictation.
    Esc,
    /// Window lost focus or became hidden: end any active hold immediately.
    Lost,
}

/// A keyboard event handed from the page listener to the universal non-composer field dictation
/// controller (`dictation-everywhere`).
pub(super) enum FieldKey {
    /// Configured push-to-talk hotkey pressed while focused in an eligible non-composer field.
    ChordStart { el: web_sys::Element, now: f64, hotkey_label: String },
    /// Main key repeat while holding configured hotkey.
    ChordDown,
    /// Main key `keyup` (debounced 40 ms for Wayland repeats).
    ChordKeyUp,
    /// Modifier released (immediate stop).
    ChordModifierUp,
    /// Bare `Space` held for `220 ms` inside an eligible non-composer field.
    SpaceHoldStart { el: web_sys::Element, now: f64 },
    /// Repeat `Space` while holding Space inside a field.
    SpaceHoldDown,
    /// `Space` released after Space-hold dictation started.
    SpaceHoldUp,
    /// `Escape`: cancel and discard active field dictation.
    Esc,
    /// Window lost focus or became hidden.
    Lost,
}

/// Singleton hook for universal default-in dictation across all non-composer text fields.
pub(super) struct FieldHook {
    pub enabled: Rc<Cell<bool>>,
    pub dictation_on: Rc<Cell<bool>>,
    pub hotkey: Rc<RefCell<DictationHotkey>>,
    pub instant_space: Rc<Cell<bool>>,
    pub holding: Rc<Cell<bool>>,
    pub listening: Rc<Cell<bool>>,
    pub send: Box<dyn Fn(FieldKey)>,
}

struct PendingSpaceHold {
    seq: u64,
    el: web_sys::Element,
    deferred_space_replace: bool,
    orig: String,
    sel_start: usize,
    sel_end: usize,
}

/// One composer, as the page's listener sees it.
pub(super) struct Entry {
    /// Its pane (`data-pane`); empty: the page's `main`.
    pub pane: String,
    /// Its box: the box handles its own bare typing keys.
    pub area: Rc<RefCell<Option<web_sys::HtmlTextAreaElement>>>,
    /// It holds a dictation started from the page listener.
    pub holding: Rc<Cell<bool>>,
    /// It has a live chat to write to.
    pub live: Rc<Cell<bool>>,
    /// Dictation is on (Settings).
    pub dictation_on: Rc<Cell<bool>>,
    /// Whether `dictation-fast-start` dev flag is on.
    pub fast_start: Rc<Cell<bool>>,
    /// Live configured push-to-talk hotkey (`Settings › Dictation`).
    pub hotkey: Rc<RefCell<DictationHotkey>>,
    /// Whether unfocused bare `Space` triggers instant dictation (`Settings › Dictation`).
    pub instant_unfocused_space: Rc<Cell<bool>>,
    /// Hands it a key.
    pub send: Box<dyn Fn(DocKey)>,
}

/// The page's one listener and the composers it serves.
#[derive(Default)]
struct Page {
    entries: RefCell<Vec<(u64, Rc<Entry>)>>,
    next: Cell<u64>,
    installed: Cell<bool>,
    /// The element last under the pointer and where (client px); none once it left the window.
    pointer: RefCell<Option<(web_sys::Element, f64, f64)>>,
    /// Active Trigger A chord holder: `(entry_id, hotkey_snapshot, main_key_up)`.
    active_chord: RefCell<Option<(u64, DictationHotkey, bool)>>,
    /// Active Trigger B unfocused Space holder: `entry_id`.
    active_instant: Cell<Option<u64>>,
    /// Suppress trailing bare `Space` repeats after modifier-first release of a `… + Space` chord.
    swallow_trailing_space: Cell<bool>,
    swallow_seq: Cell<u64>,
    /// True while `Settings › Dictation` custom chord recorder is actively listening (Lock-In #1).
    recording_hotkey: Cell<bool>,
    /// Optional singleton universal non-composer field dictation hook (`dictation-everywhere`).
    field_hook: RefCell<Option<(u64, Rc<FieldHook>)>>,
    /// Active Trigger A chord on a non-composer field: `(hotkey_snapshot, main_key_up)`.
    active_field_chord: RefCell<Option<(DictationHotkey, bool)>>,
    /// Active `220 ms` Space-hold dictation on a non-composer field.
    active_field_space: Cell<bool>,
    /// Pending `220 ms` Space-hold warmup inside a non-composer field.
    pending_field_space: RefCell<Option<PendingSpaceHold>>,
    field_space_seq: Cell<u64>,
}

thread_local! {
    static PAGE: Rc<Page> = Rc::new(Page::default());
}

/// Called by `Settings › Dictation` while the custom shortcut recorder is listening (Lock-In #1).
pub fn set_recording_hotkey(active: bool) {
    PAGE.with(|p| p.recording_hotkey.set(active));
}

/// Register the universal non-composer field dictation hook (`dictation-everywhere`).
pub(super) fn register_field_hook(hook: FieldHook) -> u64 {
    PAGE.with(|p| {
        if !p.installed.get() {
            p.installed.set(true);
            install(p.clone());
        }
        let id = p.next.get() + 1;
        p.next.set(id);
        *p.field_hook.borrow_mut() = Some((id, Rc::new(hook)));
        id
    })
}

pub(super) fn unregister_field_hook(id: u64) {
    PAGE.with(|p| {
        if p.field_hook.borrow().as_ref().is_some_and(|(hid, _)| *hid == id) {
            *p.field_hook.borrow_mut() = None;
            *p.active_field_chord.borrow_mut() = None;
            p.active_field_space.set(false);
            *p.pending_field_space.borrow_mut() = None;
            p.field_space_seq.set(p.field_space_seq.get().wrapping_add(1));
        }
    });
}

/// Attach keydown/keyup + blur/pagehide listeners to a marked same-origin Pioneer App iframe
/// document (e.g. embedded Pioneer Hub) so configured dictation hotkeys and hold-Space work inside
/// embedded apps, while never touching main-page composers and always ending holds on frame blur
/// or navigation (zero hot mic).
pub(super) fn attach_subdocument(subdoc: &web_sys::Document) {
    let Some(root) = subdoc.document_element() else { return };
    if root.has_attribute("data-pioneer-dict-attached") {
        return;
    }
    let _ = root.set_attribute("data-pioneer-dict-attached", "yes");
    PAGE.with(|p| {
        if !p.installed.get() {
            p.installed.set(true);
            install(p.clone());
        }
        for kind in ["keydown", "keyup"] {
            let p_c = p.clone();
            let d_c = subdoc.clone();
            let down = kind == "keydown";
            let cb = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
                if !ev.is_trusted() || p_c.recording_hotkey.get() {
                    return;
                }
                if !p_c.field_hook.borrow().as_ref().is_some_and(|(_, h)| h.enabled.get()) {
                    return;
                }
                // Subdocument keys ONLY drive universal field dictation (`subdocument = true`),
                // never main-page composer triggers or `panes_under`.
                handle_fast_key(&p_c, &d_c, &[], down, &ev, true);
            });
            let f = cb.into_js_value();
            let _ = subdoc.add_event_listener_with_callback_and_bool(kind, f.unchecked_ref(), true);
        }
        if let Some(frame_win) = subdoc.default_view() {
            for kind in ["blur", "pagehide"] {
                let p_b = p.clone();
                let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
                    clear_transient_state(&p_b);
                    if let Some((_, fh)) = p_b.field_hook.borrow().clone() {
                        if fh.holding.get() || fh.listening.get() {
                            (fh.send)(FieldKey::Lost);
                        }
                    }
                });
                let f = cb.into_js_value();
                let _ = frame_win.add_event_listener_with_callback(kind, f.unchecked_ref());
            }
        }
    });
}

/// Put a composer on the page's list (the listener is made with the first); its id takes it off ([`unregister`]).
pub(super) fn register(e: Entry) -> u64 {
    PAGE.with(|p| {
        if !p.installed.get() {
            p.installed.set(true);
            install(p.clone());
        }
        let id = p.next.get() + 1;
        p.next.set(id);
        p.entries.borrow_mut().push((id, Rc::new(e)));
        id
    })
}

pub(super) fn unregister(id: u64) {
    PAGE.with(|p| {
        p.entries.borrow_mut().retain(|(i, _)| *i != id);
        if p.active_chord.borrow().as_ref().is_some_and(|(cid, _, _)| *cid == id) {
            *p.active_chord.borrow_mut() = None;
        }
        if p.active_instant.get() == Some(id) {
            p.active_instant.set(None);
        }
    });
}

/// Reset all transient page-level hold/swallow state (used on blur, visibilitychange, Escape).
fn clear_transient_state(p: &Page) {
    p.swallow_trailing_space.set(false);
    p.swallow_seq.set(p.swallow_seq.get().wrapping_add(1));
    *p.active_chord.borrow_mut() = None;
    p.active_instant.set(None);
    *p.active_field_chord.borrow_mut() = None;
    p.active_field_space.set(false);
    *p.pending_field_space.borrow_mut() = None;
    p.field_space_seq.set(p.field_space_seq.get().wrapping_add(1));
}

/// Whether a composer is still on the list (one taken off while a key was handed out gets nothing more).
fn listed(p: &Page, id: u64) -> bool {
    p.entries.borrow().iter().any(|(i, _)| *i == id)
}

fn find_entry(entries: &[(u64, Rc<Entry>)], id: u64) -> Option<Rc<Entry>> {
    entries.iter().find(|(i, _)| *i == id).map(|(_, e)| e.clone())
}

/// The panes over the element under the pointer, and whether it is in the page's `main`: one walk up from it.
fn panes_under(p: &Page, doc: &web_sys::Document) -> (Vec<String>, bool) {
    let mut at = {
        let mut ptr = p.pointer.borrow_mut();
        match ptr.as_mut() {
            None => return (vec![], false),
            Some((el, x, y)) => {
                // Always resolve the live topmost element at the pointer coordinates on keypress so
                // hidden inactive tabs (`.tab-layer[data-tab-open='no']`, still connected in the DOM),
                // moved floats, or redrawn panes never steal dictation from the visible pane.
                if let Some(now) = doc.element_from_point(*x as f32, *y as f32) {
                    *el = now;
                } else if !el.is_connected() {
                    return (vec![], false);
                }
                if el.closest(".tab-layer[data-tab-open='no']").ok().flatten().is_some() {
                    return (vec![], false);
                }
                Some(el.clone())
            }
        }
    };
    let mut panes = vec![];
    let mut in_main = false;
    while let Some(el) = at {
        if let Some(id) = el.get_attribute("data-pane") {
            panes.push(id);
        }
        if el.tag_name() == "MAIN" {
            in_main = true;
        }
        at = el.parent_element();
    }
    (panes, in_main)
}

/// Focused pane id in the currently open workspace tab, if any.
fn focused_pane_id(doc: &web_sys::Document) -> Option<String> {
    doc.query_selector("main .tab-layer[data-tab-open='yes'] .pane[data-focused='yes']")
        .ok()
        .flatten()
        .and_then(|el| el.get_attribute("data-pane"))
}

/// Whether `el` is an editable text element.
fn is_editable(el: &web_sys::Element) -> bool {
    let t = el.tag_name();
    if t == "INPUT" || t == "TEXTAREA" || t == "SELECT" {
        return true;
    }
    if el.get_attribute("contenteditable").is_some_and(|v| v != "false") {
        return true;
    }
    el.closest("[contenteditable]:not([contenteditable='false'])").ok().flatten().is_some()
}

/// Whether `el` (or an ancestor) is an interactive control where bare `Space` activates/toggles.
fn is_interactive_space_control(el: &web_sys::Element) -> bool {
    if el.closest("button, a[href], summary").ok().flatten().is_some() {
        return true;
    }
    if let Ok(Some(role_el)) = el.closest("[role]") {
        if let Some(role) = role_el.get_attribute("role") {
            let r = role.trim().to_ascii_lowercase();
            if matches!(
                r.as_str(),
                "button"
                    | "checkbox"
                    | "switch"
                    | "radio"
                    | "tab"
                    | "menuitem"
                    | "combobox"
                    | "listbox"
                    | "option"
                    | "slider"
            ) {
                return true;
            }
        }
    }
    false
}

/// Whether `el` sits inside a media/modal/popup/Studio-Floor/shielded-display container that owns Space.
fn in_space_blocking_container(el: &web_sys::Element) -> bool {
    el.closest(
        "[data-takes-space], [role='dialog'], [data-dialog], .open-box, .menu-box, .settings-overlay, .project-editor, #spatial-stage[data-view='floor'], [data-display-shielded='yes']",
    )
    .ok()
    .flatten()
    .is_some()
}

/// Whether a page-level modal/dialog/Studio-Floor/shielded-display overlay is currently active.
fn page_has_blocking_overlay(doc: &web_sys::Document) -> bool {
    doc.query_selector(
        "[role='dialog'], [data-dialog], .open-box, .menu-box, .settings-overlay, .project-editor, #spatial-stage[data-view='floor'], [data-display-shielded='yes']",
    )
    .ok()
    .flatten()
    .is_some()
}

/// Match a configured [`DictationHotkey`] strictly on `KeyboardEvent.code` (Lock-In #2).
fn matches_hotkey_down(hk: &DictationHotkey, ev: &web_sys::KeyboardEvent) -> bool {
    if ev.is_composing() || ev.meta_key() {
        return false;
    }
    let code = ev.code();
    if hk.is_standalone_right_alt() {
        return code == "AltRight" && !ev.ctrl_key() && !ev.shift_key();
    }
    code == hk.code
        && ev.ctrl_key() == hk.ctrl
        && ev.alt_key() == hk.alt
        && ev.shift_key() == hk.shift
}

/// Whether releasing `code` releases one of the required modifiers of `hk` (modifier-first release).
fn is_hotkey_modifier_code(hk: &DictationHotkey, code: &str) -> bool {
    if hk.is_standalone_right_alt() {
        return false;
    }
    (hk.ctrl && matches!(code, "ControlLeft" | "ControlRight"))
        || (hk.alt && matches!(code, "AltLeft" | "AltRight"))
        || (hk.shift && matches!(code, "ShiftLeft" | "ShiftRight"))
}

fn is_pure_modifier_code(code: &str) -> bool {
    matches!(
        code,
        "ControlLeft" | "ControlRight" | "AltLeft" | "AltRight" | "ShiftLeft" | "ShiftRight" | "MetaLeft" | "MetaRight" | "OSLeft" | "OSRight"
    )
}

fn install(p: Rc<Page>) {
    let Some(win) = web_sys::window() else { return };
    let Some(doc) = win.document() else { return };
    // Where the pointer is, kept as it moves (the element under it, and the point).
    {
        let p = p.clone();
        let cb = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
            if let Some(el) = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                *p.pointer.borrow_mut() = Some((el, ev.client_x() as f64, ev.client_y() as f64));
            }
        });
        let f = cb.into_js_value();
        for kind in ["pointermove", "pointerover", "mouseover"] {
            let _ = doc.add_event_listener_with_callback_and_bool(kind, f.unchecked_ref(), true);
        }
    }
    {
        // Out of the window: over no pane.
        let p = p.clone();
        let cb = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
            if ev.related_target().is_none() {
                *p.pointer.borrow_mut() = None;
            }
        });
        let f = cb.into_js_value();
        let _ = doc.add_event_listener_with_callback_and_bool("pointerout", f.unchecked_ref(), true);
    }
    // The keys: decided at once whether a key is a composer's (and stopped), then handed to it.
    for kind in ["keydown", "keyup"] {
        let p = p.clone();
        let d = doc.clone();
        let down = kind == "keydown";
        let cb = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |ev: web_sys::KeyboardEvent| {
            if !ev.is_trusted() {
                return;
            }
            // Lock-In #1: never trigger live push-to-talk while the Settings shortcut recorder listens.
            if p.recording_hotkey.get() {
                return;
            }
            let entries: Vec<(u64, Rc<Entry>)> = p.entries.borrow().clone();
            let has_field_hook = p.field_hook.borrow().as_ref().is_some_and(|(_, h)| h.enabled.get());
            if entries.is_empty() && !has_field_hook {
                return;
            }
            let fast_start = has_field_hook || entries.iter().any(|(_, e)| e.fast_start.get());
            if !fast_start {
                handle_legacy_key(&p, &d, &entries, down, &ev);
                return;
            }
            handle_fast_key(&p, &d, &entries, down, &ev, false);
        });
        let f = cb.into_js_value();
        let _ = doc.add_event_listener_with_callback_and_bool(kind, f.unchecked_ref(), true);
    }
    // Window losing focus mid-hold: clear swallow/hold state (Lock-In #1) and end any active hold.
    {
        let p = p.clone();
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            clear_transient_state(&p);
            let entries: Vec<(u64, Rc<Entry>)> = p.entries.borrow().clone();
            for (id, e) in &entries {
                if e.holding.get() && listed(&p, *id) {
                    (e.send)(DocKey::Lost);
                }
            }
            if let Some((_, fh)) = p.field_hook.borrow().clone() {
                if fh.holding.get() {
                    (fh.send)(FieldKey::Lost);
                }
            }
        });
        let f = cb.into_js_value();
        let _ = win.add_event_listener_with_callback("blur", f.unchecked_ref());
    }
    // Tab/window hidden (`visibilitychange`): reset swallow/hold state (Lock-In #1) and end any hold.
    {
        let p = p.clone();
        let d = doc.clone();
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            if d.hidden() {
                clear_transient_state(&p);
                let entries: Vec<(u64, Rc<Entry>)> = p.entries.borrow().clone();
                for (id, e) in &entries {
                    if e.holding.get() && listed(&p, *id) {
                        (e.send)(DocKey::Lost);
                    }
                }
                if let Some((_, fh)) = p.field_hook.borrow().clone() {
                    if fh.holding.get() || fh.listening.get() {
                        (fh.send)(FieldKey::Lost);
                    }
                }
            }
        });
        let f = cb.into_js_value();
        let _ = doc.add_event_listener_with_callback("visibilitychange", f.unchecked_ref());
    }
}

/// Exact legacy Flag-OFF hold-Space-over-pane logic (100% parity when `dictation-fast-start` is OFF).
fn handle_legacy_key(
    p: &Rc<Page>,
    d: &web_sys::Document,
    entries: &[(u64, Rc<Entry>)],
    down: bool,
    ev: &web_sys::KeyboardEvent,
) {
    let key = ev.key();
    let space = key == " " || ev.code() == "Space";
    let esc = key == "Escape";
    if !space && !esc {
        return;
    }
    let target = ev.target().map(JsValue::from);
    // The box handles its own keys.
    let in_box = |e: &Entry| e.area.borrow().as_ref().is_some_and(|a| target.as_ref().is_some_and(|t| *t == JsValue::from(a.clone())));
    if esc {
        if down {
            for (id, e) in entries {
                if e.holding.get() && !in_box(e) && listed(p, *id) {
                    ev.prevent_default();
                    ev.stop_propagation();
                    (e.send)(DocKey::Esc);
                }
            }
        }
        return;
    }
    // Space, for a composer with dictation and Hold Space to talk enabled whose box it isn't in
    // (still let keyup reach an already-holding composer so a mid-hold toggle ends cleanly).
    let wanting: Vec<&(u64, Rc<Entry>)> = entries
        .iter()
        .filter(|(_, e)| e.dictation_on.get() && !in_box(e) && (e.instant_unfocused_space.get() || (!down && e.holding.get())))
        .collect();
    if wanting.is_empty() || ev.ctrl_key() || ev.alt_key() || ev.meta_key() || ev.is_composing() {
        return;
    }
    // A view over the pane that plays and pauses with Space keeps it (a video).
    if ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|e| e.closest("[data-takes-space]").ok().flatten().is_some()) {
        return;
    }
    // Not while another text field has focus.
    let typing = d.active_element().is_some_and(|a| {
        let t = a.tag_name();
        t == "INPUT" || t == "TEXTAREA" || t == "SELECT" || a.get_attribute("contenteditable").is_some_and(|v| v != "false")
    });
    if typing {
        return;
    }
    // Only over the open session: the panes under the pointer, read once for every composer.
    let mut under: Option<(Vec<String>, bool)> = None;
    let now = js_sys::Date::now();
    for (id, e) in wanting {
        let holding = e.holding.get();
        if !holding {
            let (panes, in_main) = under.get_or_insert_with(|| panes_under(p, d));
            let over = if e.pane.is_empty() { *in_main } else { panes.iter().any(|x| *x == e.pane) };
            // A pane with no chat to write to leaves Space to the page.
            if !over || !e.live.get() {
                continue;
            }
        }
        if !listed(p, *id) {
            continue;
        }
        ev.prevent_default();
        ev.stop_propagation();
        (e.send)(if down { DocKey::Down(now) } else { DocKey::Up });
    }
}

/// Fast-start Flag-ON handler: Trigger A (configured push-to-talk hotkey) + Trigger B (opt-out
/// instant unfocused bare `Space`) + Universal non-composer field dictation (`dictation-everywhere`)
/// + Lock-In #1 swallow/reset guarantees + rapid follow-up hotkey recovery.
fn handle_fast_key(
    p: &Rc<Page>,
    d: &web_sys::Document,
    entries: &[(u64, Rc<Entry>)],
    down: bool,
    ev: &web_sys::KeyboardEvent,
    subdocument: bool,
) {
    let code = ev.code();
    let key = ev.key();
    let is_space = code == "Space" || key == " ";
    let is_esc = code == "Escape" || key == "Escape";
    let field_hook = p.field_hook.borrow().as_ref().map(|(_, h)| h.clone());

    let configured_hk: Option<DictationHotkey> = entries
        .first()
        .map(|(_, e)| e.hotkey.borrow().clone())
        .or_else(|| field_hook.as_ref().map(|fh| fh.hotkey.borrow().clone()));

    // Lock-In #1: Escape ALWAYS resets `swallow_trailing_space` and cancels any active dictation
    // (including click-started field dictation so Esc cancels recording without closing modals).
    if is_esc && down {
        let field_active = field_hook.as_ref().is_some_and(|fh| fh.holding.get() || fh.listening.get());
        let had_hold = p.active_chord.borrow().is_some()
            || p.active_instant.get().is_some()
            || p.active_field_chord.borrow().is_some()
            || p.active_field_space.get()
            || field_active
            || entries.iter().any(|(_, e)| e.holding.get());
        clear_transient_state(p);
        if had_hold {
            for (id, e) in entries {
                if e.holding.get() && listed(p, *id) {
                    ev.prevent_default();
                    ev.stop_propagation();
                    (e.send)(DocKey::Esc);
                }
            }
            if let Some(fh) = field_hook.as_ref() {
                if fh.holding.get() || fh.listening.get() {
                    ev.prevent_default();
                    ev.stop_propagation();
                    (fh.send)(FieldKey::Esc);
                }
            }
        }
        return;
    }

    // Swallow trailing bare Space repeats after a modifier-first release of a `… + Space` chord so
    // zero stray spaces ever spill into a focused field, while NEVER swallowing a rapid follow-up
    // configured hotkey press (e.g., `Ctrl + Space` pressed immediately while still transcribing).
    if p.swallow_trailing_space.get() {
        let matches_hk = configured_hk.as_ref().is_some_and(|hk| matches_hotkey_down(hk, ev));
        if crate::field_dictation::should_swallow_trailing_space_event(
            is_space,
            down,
            ev.ctrl_key(),
            ev.alt_key(),
            ev.shift_key(),
            ev.meta_key(),
            matches_hk,
        ) {
            ev.prevent_default();
            ev.stop_propagation();
            let seq = p.swallow_seq.get().wrapping_add(1);
            p.swallow_seq.set(seq);
            if !down {
                let p_clear = p.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    crate::clock::sleep_ms(40).await;
                    if p_clear.swallow_seq.get() == seq {
                        p_clear.swallow_trailing_space.set(false);
                    }
                });
            }
            return;
        } else if down && !is_pure_modifier_code(&code) {
            // User already moved on to a new hotkey press or another key: clear swallow at once.
            p.swallow_trailing_space.set(false);
            p.swallow_seq.set(p.swallow_seq.get().wrapping_add(1));
        }
    }

    let now = js_sys::Date::now();

    // 1a. Continue or end an active Trigger A chord on a chat composer.
    let active_chord = p.active_chord.borrow().clone();
    if let Some((cid, hk, main_key_up)) = active_chord {
        match find_entry(entries, cid).filter(|e| e.holding.get()) {
            Some(e) => {
                if code == hk.code {
                    ev.prevent_default();
                    ev.stop_propagation();
                    if down {
                        if let Some(slot) = p.active_chord.borrow_mut().as_mut() {
                            slot.2 = false;
                        }
                        (e.send)(DocKey::ChordDown(now));
                    } else {
                        if let Some(slot) = p.active_chord.borrow_mut().as_mut() {
                            slot.2 = true;
                        }
                        (e.send)(DocKey::ChordKeyUp);
                    }
                    return;
                } else if !down && is_hotkey_modifier_code(&hk, &code) {
                    *p.active_chord.borrow_mut() = None;
                    if crate::field_dictation::should_arm_trailing_space_swallow(&hk.code, main_key_up) {
                        p.swallow_trailing_space.set(true);
                        let seq = p.swallow_seq.get().wrapping_add(1);
                        p.swallow_seq.set(seq);
                        // Safety ceiling so a lost Space keyup can never leave swallow stuck.
                        let p_safe = p.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            crate::clock::sleep_ms(1200).await;
                            if p_safe.swallow_seq.get() == seq {
                                p_safe.swallow_trailing_space.set(false);
                            }
                        });
                    }
                    (e.send)(DocKey::ChordModifierUp);
                    return;
                }
            }
            None => {
                *p.active_chord.borrow_mut() = None;
            }
        }
    }

    // 1b. Continue or end an active Trigger A chord on a non-composer field (`dictation-everywhere`).
    let active_field_chord = p.active_field_chord.borrow().clone();
    if let Some((hk, main_key_up)) = active_field_chord {
        match field_hook.as_ref().filter(|fh| fh.holding.get()) {
            Some(fh) => {
                if code == hk.code {
                    ev.prevent_default();
                    ev.stop_propagation();
                    if down {
                        if let Some(slot) = p.active_field_chord.borrow_mut().as_mut() {
                            slot.1 = false;
                        }
                        (fh.send)(FieldKey::ChordDown);
                    } else {
                        if let Some(slot) = p.active_field_chord.borrow_mut().as_mut() {
                            slot.1 = true;
                        }
                        (fh.send)(FieldKey::ChordKeyUp);
                    }
                    return;
                } else if !down && is_hotkey_modifier_code(&hk, &code) {
                    *p.active_field_chord.borrow_mut() = None;
                    if crate::field_dictation::should_arm_trailing_space_swallow(&hk.code, main_key_up) {
                        p.swallow_trailing_space.set(true);
                        let seq = p.swallow_seq.get().wrapping_add(1);
                        p.swallow_seq.set(seq);
                        let p_safe = p.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            crate::clock::sleep_ms(1200).await;
                            if p_safe.swallow_seq.get() == seq {
                                p_safe.swallow_trailing_space.set(false);
                            }
                        });
                    }
                    (fh.send)(FieldKey::ChordModifierUp);
                    return;
                }
            }
            None => {
                *p.active_field_chord.borrow_mut() = None;
            }
        }
    }

    // 1c. Continue or end an active 220 ms Space-hold on a non-composer field.
    if p.active_field_space.get() {
        match field_hook.as_ref().filter(|fh| fh.holding.get()) {
            Some(fh) => {
                if is_space {
                    ev.prevent_default();
                    ev.stop_propagation();
                    if down {
                        (fh.send)(FieldKey::SpaceHoldDown);
                    } else {
                        p.active_field_space.set(false);
                        (fh.send)(FieldKey::SpaceHoldUp);
                    }
                    return;
                }
            }
            None => {
                p.active_field_space.set(false);
            }
        }
    }

    // 1d. Cancel or complete a pending 220 ms Space-hold warmup inside a non-composer field.
    if p.pending_field_space.borrow().is_some() {
        if is_space && !down {
            let pending = p.pending_field_space.borrow_mut().take();
            p.field_space_seq.set(p.field_space_seq.get().wrapping_add(1));
            if let Some(pend) = pending {
                if pend.deferred_space_replace && pend.el.is_connected() {
                    let s = crate::dictation_queue::clamp_char_boundary(&pend.orig, pend.sel_start);
                    let e = crate::dictation_queue::clamp_char_boundary(&pend.orig, pend.sel_end).max(s);
                    let replaced = format!("{} {}", &pend.orig[..s], &pend.orig[e..]);
                    let next_caret = s + 1;
                    crate::field_dictation::write_field_value(&pend.el, &replaced, next_caret, next_caret, Some(" "));
                }
            }
            return;
        } else if is_space && down {
            // Suppress repeated spaces during the 220 ms hold warmup window.
            ev.prevent_default();
            return;
        } else if down {
            // Key rollover onto another key cancels warmup immediately.
            let pending = p.pending_field_space.borrow_mut().take();
            p.field_space_seq.set(p.field_space_seq.get().wrapping_add(1));
            if let Some(pend) = pending {
                let printable = !ev.ctrl_key()
                    && !ev.alt_key()
                    && !ev.meta_key()
                    && (key.chars().count() == 1 || key == "Enter" || key == "Tab");
                if pend.deferred_space_replace && printable && pend.el.is_connected() {
                    let s = crate::dictation_queue::clamp_char_boundary(&pend.orig, pend.sel_start);
                    let e = crate::dictation_queue::clamp_char_boundary(&pend.orig, pend.sel_end).max(s);
                    let replaced = format!("{} {}", &pend.orig[..s], &pend.orig[e..]);
                    let next_caret = s + 1;
                    crate::field_dictation::write_field_value(&pend.el, &replaced, next_caret, next_caret, Some(" "));
                }
            }
        }
    }

    // 2. Continue or end an active Trigger B unfocused Space hold.
    if let Some(iid) = p.active_instant.get() {
        match find_entry(entries, iid).filter(|e| e.holding.get()) {
            Some(e) => {
                if is_space {
                    ev.prevent_default();
                    ev.stop_propagation();
                    (e.send)(if down { DocKey::InstantSpaceDown(now) } else { DocKey::InstantSpaceUp });
                    return;
                }
            }
            None => {
                p.active_instant.set(None);
            }
        }
    }

    // Only keydown starts a new hold.
    if !down || ev.repeat() {
        return;
    }

    let dictation_on = entries
        .first()
        .map(|(_, e)| e.dictation_on.get())
        .or_else(|| field_hook.as_ref().map(|fh| fh.dictation_on.get()))
        .unwrap_or(false);
    if !dictation_on {
        return;
    }
    let Some(hk) = configured_hk else { return };

    // 3. Trigger A — Configured Push-to-Talk Hotkey (`Ctrl + Space` default, `0 ms` hold delay).
    if matches_hotkey_down(&hk, ev) {
        let active_el = d.active_element();
        let active_val = active_el.as_ref().map(|a| JsValue::from(a.clone()));
        // (1) If focus is inside a registered live chat composer's `<textarea>`, target THAT composer.
        if let Some((id, e)) = entries.iter().find(|(_, e)| {
            e.dictation_on.get()
                && e.live.get()
                && e.area
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| active_val.as_ref().is_some_and(|av| *av == JsValue::from(a.clone())))
        }) {
            ev.prevent_default();
            ev.stop_propagation();
            e.holding.set(true);
            *p.active_chord.borrow_mut() = Some((*id, hk, false));
            (e.send)(DocKey::ChordStart { now, in_box: true });
            return;
        }
        // (1b) Universal default-in field dictation (`dictation-everywhere`): if focus is inside
        // ANY eligible non-composer `<input>` or `<textarea>` (including modals, Agent Create/Edit,
        // Settings, dialogs, and embedded Pioneer Apps), dictate directly into that field!
        if let Some(fh) = field_hook.as_ref().filter(|fh| fh.enabled.get() && fh.dictation_on.get()) {
            if let Some(active) = active_el.as_ref().filter(|a| crate::field_dictation::is_dictatable_element(a)) {
                ev.prevent_default();
                ev.stop_propagation();
                let label = hk.kbd_label();
                fh.holding.set(true);
                *p.active_field_chord.borrow_mut() = Some((hk, false));
                (fh.send)(FieldKey::ChordStart { el: active.clone(), now, hotkey_label: label });
                return;
            }
        }
        // (2) Outside a chat composer or dictatable field: subdocuments never trigger main-page
        // composers, and top-page overlays block background composer triggers.
        if subdocument || page_has_blocking_overlay(d) {
            return;
        }
        // Target focused live chat pane first (keyboard-only users never need to hover the mouse!).
        let target = focused_pane_id(d)
            .and_then(|fp| {
                entries
                    .iter()
                    .find(|(_, e)| e.dictation_on.get() && e.live.get() && e.pane == fp)
                    .cloned()
            })
            // Fallback: live chat pane under pointer.
            .or_else(|| {
                let (panes, in_main) = panes_under(p, d);
                entries
                    .iter()
                    .find(|(_, e)| {
                        e.dictation_on.get()
                            && e.live.get()
                            && if e.pane.is_empty() { in_main } else { panes.iter().any(|x| *x == e.pane) }
                    })
                    .cloned()
            })
            // Final fallback: single-pane main composer.
            .or_else(|| {
                entries
                    .iter()
                    .find(|(_, e)| e.dictation_on.get() && e.live.get() && e.pane.is_empty())
                    .cloned()
            });

        if let Some((id, e)) = target.filter(|(_, e)| e.instant_unfocused_space.get()) {
            ev.prevent_default();
            ev.stop_propagation();
            e.holding.set(true);
            *p.active_chord.borrow_mut() = Some((id, hk, false));
            (e.send)(DocKey::ChordStart { now, in_box: false });
        }
        return;
    }

    // 3b. Trigger C for non-composer fields (`dictation-everywhere`): `220 ms` bare `Space` hold
    // inside any focused eligible `<input>` or `<textarea>` (matching main composer ergonomics:
    // fast taps type a normal space; holding 220 ms starts dictating at the caret / over selection).
    if is_space
        && !ev.ctrl_key()
        && !ev.alt_key()
        && !ev.meta_key()
        && !ev.shift_key()
        && !ev.is_composing()
    {
        if let Some(fh) = field_hook.as_ref().filter(|fh| fh.enabled.get() && fh.dictation_on.get() && fh.instant_space.get()) {
            if let Some(active) = d.active_element().filter(|a| crate::field_dictation::is_dictatable_element(a)) {
                if let Some(anc) = crate::field_dictation::read_field_anchor(&active) {
                    let seq = p.field_space_seq.get().wrapping_add(1);
                    p.field_space_seq.set(seq);
                    let deferred_space_replace = anc.has_selection();
                    if deferred_space_replace {
                        // Preserve highlighted selection during the 220 ms hold warmup.
                        ev.prevent_default();
                    }
                    *p.pending_field_space.borrow_mut() = Some(PendingSpaceHold {
                        seq,
                        el: active.clone(),
                        deferred_space_replace,
                        orig: anc.orig,
                        sel_start: anc.start,
                        sel_end: anc.end,
                    });
                    let p_t = p.clone();
                    let fh_t = fh.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        crate::clock::sleep_ms(220).await;
                        if p_t.field_space_seq.get() != seq {
                            return;
                        }
                        let Some(pend) = p_t.pending_field_space.borrow_mut().take() else {
                            return;
                        };
                        if pend.seq != seq || !pend.el.is_connected() || !fh_t.enabled.get() || !fh_t.dictation_on.get() {
                            return;
                        }
                        // Strip the single warmup space if browser typed it (non-selection path).
                        if !pend.deferred_space_replace {
                            if let Some(cur_val) = crate::field_dictation::read_field_value(&pend.el) {
                                let expected = format!("{} {}", &pend.orig[..pend.sel_start], &pend.orig[pend.sel_end..]);
                                if cur_val == expected {
                                    crate::field_dictation::write_field_value(
                                        &pend.el,
                                        &pend.orig,
                                        pend.sel_start,
                                        pend.sel_end,
                                        None,
                                    );
                                }
                            }
                        }
                        fh_t.holding.set(true);
                        p_t.active_field_space.set(true);
                        (fh_t.send)(FieldKey::SpaceHoldStart {
                            el: pend.el,
                            now: js_sys::Date::now(),
                        });
                    });
                    return;
                }
            }
        }
    }

    // 4. Trigger B — Instant Bare `Space` (`0 ms` hold delay) when NOT focused in a text box
    //    (strictly opt-out via `dictation_instant_unfocused_space`; never fires from subdocuments).
    if subdocument || !entries.iter().any(|(_, e)| e.instant_unfocused_space.get()) {
        return;
    }
    if !is_space || ev.ctrl_key() || ev.alt_key() || ev.meta_key() || ev.shift_key() || ev.is_composing() {
        return;
    }
    // Guard 1 & 2 & 3 on active element AND event target.
    if let Some(active) = d.active_element() {
        if is_editable(&active) || is_interactive_space_control(&active) || in_space_blocking_container(&active) {
            return;
        }
    }
    if let Some(tel) = ev.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
        if is_editable(&tel) || is_interactive_space_control(&tel) || in_space_blocking_container(&tel) {
            return;
        }
    }
    if page_has_blocking_overlay(d) {
        return;
    }

    // Target resolution: if pointer is over a `.pane`, ONLY target that pane (so hovering a Git,
    // Code, or Settings widget never steals Space to dictate into a neighboring chat pane!).
    // If pointer is not over any `.pane` (e.g. keyboard-only), fall back to the focused live chat pane.
    let (panes, in_main) = panes_under(p, d);
    let target = if !panes.is_empty() {
        entries
            .iter()
            .find(|(_, e)| e.dictation_on.get() && e.live.get() && !e.pane.is_empty() && panes.iter().any(|x| *x == e.pane))
            .cloned()
    } else if in_main {
        entries
            .iter()
            .find(|(_, e)| e.dictation_on.get() && e.live.get() && e.pane.is_empty())
            .cloned()
            .or_else(|| {
                focused_pane_id(d).and_then(|fp| {
                    entries
                        .iter()
                        .find(|(_, e)| e.dictation_on.get() && e.live.get() && e.pane == fp)
                        .cloned()
                })
            })
    } else {
        focused_pane_id(d).and_then(|fp| {
            entries
                .iter()
                .find(|(_, e)| e.dictation_on.get() && e.live.get() && e.pane == fp)
                .cloned()
        })
    };

    if let Some((id, e)) = target.filter(|(_, e)| e.instant_unfocused_space.get()) {
        ev.prevent_default();
        ev.stop_propagation();
        e.holding.set(true);
        p.active_instant.set(Some(id));
        (e.send)(DocKey::InstantSpaceStart(now));
    }
}
