//! The composer: the prompt box and its bar (agent pill, mode, hints, microphone, send or stop).
//!
//! - Enter sends; while a turn runs, Enter queues the message as a chip (edit, drop, stop and send);
//!   Enter on an empty box, or Tell it now, tells the queued messages to the running turn,
//!   and queued messages go in order when the turn ends.
//! - `/` at the start lists the agent's own commands and the chat's (new, stop, review).
//! - `@` completes a path in the session's folder segment by segment (`@src/` lists src; the segment
//!   matches fuzzily; Tab or Enter or a click picks); a picked file stays in the text as
//!   `@src/a.py` and goes as a resource link.
//! - Images pasted (a screenshot), dropped or picked with the paperclip (`Alt U`) go to the tray
//!   above the text as thumbnails, with `[image1]`, `[image2]`… put in at the cursor; files pasted
//!   from a file manager or dropped become chips. See `crate::attach`. An image is kept by the host
//!  the moment it comes in, and the draft holds only its reference; a pasted one (or one
//!   dropped without a path) is first rescaled in the page so its long side is at most 2048 px; one
//!   attached with the paperclip or by its path stays full size.
//! - Hold Space to talk, as Claude Code does it: the hold is seen in what lands in the box, a space
//!   then the key's repeat spaces arriving fast. The first repeat shows "keep holding…"; then the
//!   warmup spaces are taken out and it listens. Release is Space's keyup or the repeats stopping for
//!   150 ms. A tap is a space. The microphone toggles the same. Words are never sent; Esc while
//!   listening puts the box back as it was.
//! - The box grows with its text up to 40% of the window, then scrolls inside, keeping the line being
//!   dictated in view; it shrinks back when the text goes.
//! - Shift Tab steps the agent's mode; Esc takes the latest queued message back, Esc Esc stops all.

use std::{cell::RefCell, rc::Rc};

use std::collections::HashMap;

use agent_client_protocol_schema::v1::{PromptCapabilities, SessionConfigOption, SessionId, SessionModeState};
use dioxus::prelude::*;
use wasm_bindgen::JsCast;
use wire::{AgentKind, CommandInfo};

use super::{AgentPill, ModeControl, next_mode};
use crate::attach::{self as at, DraftFile, DraftImage};
use crate::model::{ChatIntent, Dictation, SessionLog, TurnState};
use wire::PathEntry;

/// What came in by paste, drop or the file picker: the files the browser gave, and the paths a
/// file manager gave (`text/uri-list`).
struct Incoming {
    files: Vec<web_sys::File>,
    uris: Vec<String>,
    /// A file picked by `@` outside the folder: the `@` word's place, and the full path.
    at_pick: Option<(usize, usize, String)>,
    /// From the paperclip's file picker: an image is attached full size, not rescaled.
    picked: bool,
}

/// An image read in the page, ready for the host to keep: its type, bytes (base64) and pixels, and
/// the pixels it came with when it was rescaled.
pub(crate) struct Prepared {
    pub(crate) mime: String,
    pub(crate) data: String,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) from: Option<(u32, u32)>,
}

/// The browser's own decode of an image (createImageBitmap), resampled to `to` (high quality) when given.
async fn bitmap(blob: &web_sys::Blob, to: Option<(u32, u32)>) -> Result<web_sys::ImageBitmap, String> {
    let w = web_sys::window().ok_or("no window")?;
    let p = match to {
        None => w.create_image_bitmap_with_blob(blob),
        Some((tw, th)) => {
            let o = web_sys::ImageBitmapOptions::new();
            o.set_resize_width(tw);
            o.set_resize_height(th);
            o.set_resize_quality(web_sys::ResizeQuality::High);
            w.create_image_bitmap_with_blob_and_image_bitmap_options(blob, &o)
        }
    }
    .map_err(|_| "the browser could not read it".to_string())?;
    let v = wasm_bindgen_futures::JsFuture::from(p).await.map_err(|_| "the browser could not read it".to_string())?;
    v.dyn_into::<web_sys::ImageBitmap>().map_err(|_| "the browser could not read it".to_string())
}

/// A file's bytes in base64, read by the browser.
async fn b64_of(file: &web_sys::File) -> Result<String, String> {
    data_url(file).await.and_then(|d| d.split_once(',').map(|(_, b)| b.to_owned())).ok_or_else(|| "the browser could not read it".to_string())
}

/// A pasted image as it goes in: long side at most
/// `wire::PASTE_MAX_SIDE`, aspect kept, never upscaled, drawn by the browser's canvas and encoded
/// PNG, or as its own JPEG or WebP when that is smaller. One that fits already goes as it came.
async fn shrink_image(file: &web_sys::File, mime: &str) -> Result<Prepared, String> {
    shrink_to(file, mime, wire::PASTE_MAX_SIDE).await
}

/// An image with its long side at most `max` (a chat's icon picture: `wire::icon::ICON_MAX_SIDE`, turn
/// 108), as a pasted image is shrunk.
pub(crate) async fn shrink_to(file: &web_sys::File, mime: &str, max: u32) -> Result<Prepared, String> {
    let whole = bitmap(file, None).await?;
    let (w, h) = (whole.width(), whole.height());
    whole.close();
    let Some((tw, th)) = at::fit(w, h, max) else {
        return Ok(Prepared { mime: mime.to_owned(), data: b64_of(file).await?, w, h, from: None });
    };
    // The browser resamples it (high quality), then the canvas encodes it.
    let bmp = bitmap(file, Some((tw, th))).await?;
    let fail = |_| "the browser could not rescale it".to_string();
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let canvas: web_sys::HtmlCanvasElement = doc.create_element("canvas").map_err(fail)?.dyn_into().map_err(|_| "the browser could not rescale it".to_string())?;
    canvas.set_width(tw);
    canvas.set_height(th);
    let g: web_sys::CanvasRenderingContext2d =
        canvas.get_context("2d").map_err(fail)?.ok_or("the browser could not rescale it")?.dyn_into().map_err(|_| "the browser could not rescale it".to_string())?;
    g.draw_image_with_image_bitmap(&bmp, 0.0, 0.0).map_err(fail)?;
    bmp.close();
    let mut best = ("image/png".to_owned(), canvas.to_data_url_with_type("image/png").map_err(fail)?);
    let own = if mime == "image/jpg" { "image/jpeg" } else { mime };
    if matches!(own, "image/jpeg" | "image/webp") {
        if let Ok(u) = canvas.to_data_url_with_type_and_encoder_options(own, &wasm_bindgen::JsValue::from_f64(0.92)) {
            if u.starts_with(&format!("data:{own};")) && u.len() < best.1.len() {
                best = (own.to_owned(), u);
            }
        }
    }
    let data = best.1.split_once(',').map(|(_, b)| b.to_owned()).ok_or("the browser could not rescale it")?;
    Ok(Prepared { mime: best.0, data, w: tw, h: th, from: Some((w, h)) })
}

/// An attached image as it came: full size (its pixels read when the browser can).
async fn full_image(file: &web_sys::File, mime: &str) -> Result<Prepared, String> {
    let (w, h) = match bitmap(file, None).await {
        Ok(b) => {
            let wh = (b.width(), b.height());
            b.close();
            wh
        }
        Err(_) => (0, 0),
    };
    Ok(Prepared { mime: mime.to_owned(), data: b64_of(file).await?, w, h, from: None })
}

/// The host keeps the image now, and the tray's entry is its reference. An agent may take at most so much
/// base64 per image (`limit`: Claude's 10 MB, and its name): a bigger one is not taken.
async fn keep_for_tray(call: Option<&super::widgets::GitCall>, folder: &str, session: &str, limit: Option<(usize, String)>, p: Prepared, name: String) -> Result<DraftImage, String> {
    if let Some((most, who)) = limit.filter(|(most, _)| p.data.len() > *most) {
        return Err(format!("{:.1} MB after rescaling, over {who}'s {} MB for one image", p.data.len() as f64 / 1_048_576.0, most / 1_048_576));
    }
    let Some(call) = call.filter(|_| !folder.is_empty() && !session.is_empty()) else { return Err("no folder for this chat".into()) };
    let k = super::widgets::ask::<wire::KeptImage>(call, wire::GitRequest::KeepImage { folder: folder.to_owned(), session: session.to_owned(), mime: p.mime.clone(), data: p.data }).await?;
    Ok(DraftImage { n: 0, mime: p.mime, data: String::new(), name, file: Some(k.file), size: k.size, w: p.w, h: p.h, from: p.from })
}

fn glyph_of(dir: bool) -> &'static str {
    if dir { "folder" } else { "file" }
}

/// The folder `@` lists, as its menu's heading shows it.
fn shown_dir(dir: &str) -> String {
    if dir.is_empty() { "./".to_owned() } else { dir.to_owned() }
}

/// A `selectionStart` (UTF-16 units) as a byte index into `t`.
fn byte_at(t: &str, units: u32) -> usize {
    let mut u = 0u32;
    for (i, c) in t.char_indices() {
        if u >= units {
            return i;
        }
        u += c.len_utf16() as u32;
    }
    t.len()
}

/// A file's `data:` address, read by the browser.
async fn data_url(file: &web_sys::File) -> Option<String> {
    use wasm_bindgen::closure::Closure;
    let reader = web_sys::FileReader::new().ok()?;
    let (tx, rx) = futures::channel::oneshot::channel::<Option<String>>();
    let r2 = reader.clone();
    let done = Closure::once(move |_: web_sys::Event| {
        let _ = tx.send(r2.result().ok().and_then(|v| v.as_string()));
    });
    reader.set_onloadend(Some(done.as_ref().unchecked_ref()));
    reader.read_as_data_url(file).ok()?;
    let out = rx.await.ok().flatten();
    drop(done);
    out
}

/// A file's text, if it reads as text (no NUL in its first 8000 characters).
async fn file_text(file: &web_sys::File) -> Option<String> {
    let v = wasm_bindgen_futures::JsFuture::from(file.text()).await.ok()?;
    v.as_string().filter(|t| !t.chars().take(8000).any(|c| c == '\0'))
}

/// The files and file paths a paste or drop carries; `None` when it carries neither (plain text).
fn incoming_of(dt: &web_sys::DataTransfer) -> Option<Incoming> {
    let mut files = Vec::new();
    if let Some(list) = dt.files() {
        for i in 0..list.length() {
            if let Some(f) = list.item(i) {
                files.push(f);
            }
        }
    }
    let uris: Vec<String> = dt
        .get_data("text/uri-list")
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("file://"))
        .map(str::to_owned)
        .collect();
    (!files.is_empty() || !uris.is_empty()).then_some(Incoming { files, uris, at_pick: None, picked: false })
}

/// The chat's own slash commands.
const CHAT_COMMANDS: &[(&str, &str)] = &[
    ("new", "start a new session"),
    ("stop", "stop the running turn"),
    ("review", "review the files this session changed"),
    ("shutdown", "stop this chat's agent; the chat stays"),
    ("archive", "put this chat away (Undo in the bar)"),
];

/// The first repeat comes after the keyboard's repeat delay (~600–660 ms on typical desktop
/// configurations); subsequent repeats arrive quickly (~40/s).
const FIRST_REPEAT_MS: f64 = 700.0;
const REPEAT_MS: f64 = 120.0;
/// No repeat for this long ends a hold whose key sends no keyups (an input method may never send
/// one). A key whose keyups have been seen is down until a keyup says otherwise: a gap in its
/// repeats (a busy machine holding them back) is not a release (such a gap split one hold
/// into two dictations).
const RELEASE_MS: f64 = 150.0;
/// A Space keyup ends a hold only if nothing follows it for this long.
const RELEASE_DEBOUNCE_MS: i32 = 100;
/// `dictation-fast-start`: 40 ms Wayland `his-hold.json` repeat-coalescing grace timer on `keyup`.
const FAST_RELEASE_DEBOUNCE_MS: i32 = 40;
/// `dictation-fast-start`: deterministic 220 ms hold-Space timer inside `<textarea>`.
const FAST_HOLD_BOX_MS: i32 = 220;
/// `dictation-fast-start`: accidental brief tap cutoff (`< 150 ms` discards + stops mic synchronously).
const FAST_BRIEF_TAP_MS: f64 = 150.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum TriggerKind {
    Legacy,
    Chord,
    InstantSpace,
    BoxHold220,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// One space: a tap, unless repeats follow.
    Tap,
    /// The first repeat came: "keep holding…".
    Warm,
    Listening,
}

/// A run of spaces typed at one place, for hold-to-talk.
#[derive(Clone, PartialEq, Debug)]
struct Run {
    /// The box before the first space, and the UTF-8 byte selection span `[pos..end]`.
    orig: String,
    pos: usize,
    end: usize,
    count: usize,
    last: f64,
    started_at: f64,
    phase: Phase,
    /// Seen from the page (pointer over the session, nothing focused), not from the box.
    doc: bool,
    /// A Space keyup came during this run: the key sends keyups, so only a keyup ends the hold.
    ups: bool,
    /// The key's keydowns (and spaces it typed) so far: a keyup ends the hold only if none came after
    /// it, told by order, not by the events' times (a keyup and the keydown 0.3 ms after it often
    /// share a millisecond).
    downs: u32,
    trigger: TriggerKind,
    /// True when bare `Space` was prevented over a non-empty selection so Hold Space never clobbers
    /// the highlight; a short tap (< 220 ms) applies the deferred single-space replacement on keyup.
    deferred_space_replace: bool,
}

/// Capture the composer's current selection range `[start..end]` as UTF-8 byte offsets in `orig`.
/// Whether the composer can safely skip forced-layout height re-measurement on this keystroke.
///
/// While the box is already sized for a single line, its icon state has not changed, and the draft
/// is plain ASCII with no newline well inside the conservative single-line character cap, its height
/// cannot change — skipping the `getBoundingClientRect` / `height: auto` / `scrollHeight` round-trip
/// avoids 3 synchronous layout reflows per keystroke.
pub(crate) fn can_skip_resize_measure(
    text: &str,
    was_single_line: bool,
    icon_changed: bool,
    safe_ascii_cap: usize,
) -> bool {
    was_single_line
        && !icon_changed
        && safe_ascii_cap > 0
        && !text.contains('\n')
        && text.is_ascii()
        && text.len() <= safe_ascii_cap
}

/// Conservative ASCII character budget that fits on one line for a textarea of `width_px` pixels.
pub(crate) fn single_line_ascii_cap(width_px: f64) -> usize {
    if width_px < 120.0 {
        return 0;
    }
    // ~10.5 px per wide character plus horizontal padding margin.
    (((width_px - 28.0).max(0.0) / 10.5).floor() as usize).clamp(16, 128)
}

#[derive(Clone, Copy, Default)]
struct ComposerResizeState {
    measured: bool,
    single_line: bool,
    single_line_h: f64,
    safe_ascii_cap: usize,
    last_width_px: i32,
    last_icon_on: bool,
}

fn capture_selection(
    area: &Rc<RefCell<Option<web_sys::HtmlTextAreaElement>>>,
    orig: &str,
    use_dom: bool,
) -> crate::dictation_queue::DictationAnchor {
    if !use_dom {
        return crate::dictation_queue::DictationAnchor::caret(orig.to_owned(), orig.len());
    }
    let Some(a) = area.borrow().clone() else {
        return crate::dictation_queue::DictationAnchor::caret(orig.to_owned(), orig.len());
    };
    let start = a
        .selection_start()
        .ok()
        .flatten()
        .map(|u| crate::dictation_queue::utf16_to_byte_offset(orig, u as usize))
        .unwrap_or(orig.len());
    let end = a
        .selection_end()
        .ok()
        .flatten()
        .map(|u| crate::dictation_queue::utf16_to_byte_offset(orig, u as usize))
        .unwrap_or(start);
    let is_focused = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .is_some_and(|el| {
            let node_a: &web_sys::Node = a.as_ref();
            let node_el: &web_sys::Node = el.as_ref();
            node_a == node_el
        });
    if !is_focused {
        // An unfocused textarea keeps an invisible selection range in the DOM; collapse to a
        // caret so starting dictation from outside the box never deletes text the user cannot see
        // highlighted.
        return crate::dictation_queue::DictationAnchor::caret(orig.to_owned(), end);
    }
    crate::dictation_queue::DictationAnchor::range(orig.to_owned(), start, end)
}

use super::hold_space::DocKey;

/// Whether the page was opened with `?debug=keys`.
fn debug_keys() -> bool {
    web_sys::window().and_then(|w| w.location().search().ok()).is_some_and(|q| q.contains("debug=keys"))
}

/// With `?debug=keys`: every keydown, keyup, beforeinput and input event on the box, as the browser
/// delivers it, goes to the host's `state/key-events.log` (one JSON line each).
fn log_key_events(el: &web_sys::Element, on_intent: EventHandler<ChatIntent>) {
    use wasm_bindgen::{JsCast, closure::Closure};
    for kind in ["keydown", "keyup", "beforeinput", "input"] {
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            let mut o = serde_json::json!({ "type": ev.type_(), "t": ev.time_stamp() });
            if let Some(k) = ev.dyn_ref::<web_sys::KeyboardEvent>() {
                o["key"] = k.key().into();
                o["code"] = k.code().into();
                o["keyCode"] = k.key_code().into();
                o["repeat"] = k.repeat().into();
                o["isComposing"] = k.is_composing().into();
            }
            if let Some(i) = ev.dyn_ref::<web_sys::InputEvent>() {
                o["inputType"] = i.input_type().into();
                o["data"] = i.data().into();
                o["isComposing"] = i.is_composing().into();
            }
            on_intent.call(ChatIntent::KeyLog(o.to_string()));
        });
        let _ = el.add_event_listener_with_callback(kind, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Where a single space was inserted, if `v` is `cur` with one space added.
fn one_space_inserted(cur: &str, v: &str) -> Option<usize> {
    if v.len() != cur.len() + 1 {
        return None;
    }
    let p = cur.bytes().zip(v.bytes()).take_while(|(a, b)| a == b).count();
    (v.as_bytes().get(p) == Some(&b' ') && v.get(p + 1..) == cur.get(p..)).then_some(p)
}

/// Prompt recall: given the key, which prompt back the box shows now (if it still holds exactly
/// that), and whether the box is empty (whitespace only), the prompt back to show (0: empty the
/// box), or `None` to leave the key to the box.
fn recall_step(k: &Key, browsing: Option<usize>, empty: bool) -> Option<usize> {
    match (k, browsing) {
        (Key::ArrowUp, Some(n)) => Some(n + 1),
        (Key::ArrowUp, None) if empty => Some(1),
        (Key::ArrowDown, Some(n)) => Some(n - 1),
        (Key::Escape, Some(_)) => Some(0),
        _ => None,
    }
}

#[cfg(test)]
mod recall_tests {
    use super::*;

    #[test]
    fn up_only_from_an_empty_box_then_through_the_history() {
        // Empty (or whitespace): Up takes the latest; a box with text keeps its arrows.
        assert_eq!(recall_step(&Key::ArrowUp, None, true), Some(1));
        assert_eq!(recall_step(&Key::ArrowUp, None, false), None);
        assert_eq!(recall_step(&Key::ArrowDown, None, true), None);
        assert_eq!(recall_step(&Key::Escape, None, true), None);
        // Browsing: Up older, Down newer and back to empty, Esc empties.
        assert_eq!(recall_step(&Key::ArrowUp, Some(1), false), Some(2));
        assert_eq!(recall_step(&Key::ArrowDown, Some(2), false), Some(1));
        assert_eq!(recall_step(&Key::ArrowDown, Some(1), false), Some(0));
        assert_eq!(recall_step(&Key::Escape, Some(3), false), Some(0));
        // Other keys are the box's.
        assert_eq!(recall_step(&Key::ArrowLeft, Some(1), false), None);
    }
}

#[derive(Clone, PartialEq)]
enum Menu {
    None,
    Slash(Vec<(String, String, bool)>), // (name, description, the chat's own)
    /// `@` completion: the folder listed (with its `/`), its matching entries, and a note
    /// ("reading…", an error, or none).
    Paths { dir: String, items: Vec<PathEntry>, note: Option<String> },
}

#[component]
pub fn Composer(
    /// The session prompts go to; `None` disables the composer.
    session: Option<SessionId>,
    turn: TurnState,
    /// The turn is held open only by background agents it started: `turn` says idle, so
    /// Enter sends; Stop is offered too, and stops the turn and its agents.
    #[props(default)] held_open: bool,
    /// Its turn over, its sub-agents or background commands still working: Enter sends, and Stop
    /// is offered too, as for a held turn. Stop leaves background commands running (ACP v1 has no way to
    /// stop one).
    #[props(default)] others_working: bool,
    #[props(default)] modes: Option<SessionModeState>,
    #[props(default)] options: Option<Vec<SessionConfigOption>>,
    #[props(default)] agent: Option<(AgentKind, String)>,
    /// Its agent keeps snapshots the host reads, so /review is offered (our harness's chats).
    #[props(default)] reviews: bool,
    /// Messages waiting for the turn to end.
    #[props(default)] queue: Vec<String>,
    /// Which of them were told to the running turn already, parallel to `queue`.
    #[props(default)] queue_mid: Vec<bool>,
    /// Which of them are mail, by sender, parallel to `queue`: a chip of its own, never the
    /// design rule to edit.
    #[props(default)] queue_mail: Vec<Option<String>>,
    /// Number of mid-turn steers currently in flight for this chat.
    #[props(default)] inflight_steers: usize,
    /// Why they couldn't be told mid-turn, when they couldn't.
    #[props(default)] queue_note: Option<String>,
    /// The agent takes new information during a turn (its `_meta.steering.supported`).
    #[props(default)] steering: bool,
    /// The agent's own slash commands.
    #[props(default)] commands: Vec<CommandInfo>,
    /// The session's folder: `@` completes paths in it.
    #[props(default)] folder: String,
    /// What the agent takes besides text (images, embedded files); `None` before it has run here.
    #[props(default)] caps: Option<PromptCapabilities>,
    /// Dictation, as the mount runs it.
    #[props(default)] dictation: Dictation,
    /// A placeholder in place of the usual one (an archived chat: "Send to restore …").
    #[props(default)] placeholder: Option<String>,
    /// The pane it sits in: hold Space dictates here only when this pane is under the pointer.
    #[props(default)] pane: String,
    /// The chat's log, for Up in an empty box: its earlier prompts.
    #[props(default)] log: Option<SessionLog>,
    /// The chat's icon: in the box's upper-left corner, the first line pushed in past it.
    /// Until one is chosen, the corner shows the chat's agent icon.
    #[props(default)] icon: Option<wire::icon::Icon>,
    /// The chat the corner icon belongs to: a click (or right-click) on it opens the icon picker.
    #[props(default)] icon_chat: Option<SessionId>,
    on_intent: EventHandler<ChatIntent>,
) -> Element {
    // The unsent message is the chat's, and the box holds no copy of it: its text, the
    // tray's images and file chips and the `@` paths picked are read from and written to the chat's
    // log (`SessionLog::draft`, through `drafts::Field`), so every box showing the chat shows the one
    // message, and it outlives any box. `bound_to` is the chat the box writes to now: none while it can't
    // send (read-only, live elsewhere), when it shows nothing and writes nothing.
    let draft_of = log.filter(|_| session.is_some());
    let mut bound_to = use_signal(|| draft_of);
    // Deferred send while dictation finalization is in flight.
    let mut pending_send = use_signal(|| false);
    let mut pending_send_gen = use_signal(|| 0u64);
    let mut pending_send_note = use_signal(|| None::<String>);
    use_effect(use_reactive!(|draft_of| {
        if *bound_to.peek() != draft_of {
            bound_to.set(draft_of);
            if *pending_send.peek() {
                pending_send.set(false);
            }
            if pending_send_note.peek().is_some() {
                pending_send_note.set(None);
            }
        }
    }));
    let fields = crate::drafts::Fields::of(bound_to);
    let crate::drafts::Fields { text, images, files, refs, .. } = fields;
    // Prompt recall and a dictation's base are the chat's too (see `SessionLog::recall`,
    // `SessionLog::dictation_base`).
    let recall_get = move || bound_to.peek().and_then(|l| l.recall.peek().clone());
    let recall_set = move |v: Option<(usize, String)>| {
        if let Some(l) = *bound_to.peek() {
            let mut r = l.recall;
            r.set(v);
        }
    };
    let base_get = move || bound_to.peek().and_then(|l| l.dictation_base.peek().clone());
    let base_set = move |v: Option<(crate::dictation_queue::DictationAnchor, u32)>| {
        if let Some(l) = *bound_to.peek() {
            let mut b = l.dictation_base;
            if *b.peek() != v {
                b.set(v);
            }
        }
    };
    // This box's own view of it: the `@` menu's highlighted row, and the caret (a byte index; the
    // text can change under it from another box, so it is clamped where it is used).
    let mut picked = use_signal(|| 0usize);
    let mut cursor = use_signal(|| text.peek().len());
    let mut listing = use_signal(HashMap::<String, Result<Vec<PathEntry>, String>>::new);
    let mut at_closed = use_signal(|| None::<usize>);
    let mut att_note = use_signal(|| None::<String>);
    let mut drag_over = use_signal(|| false);
    let area: Rc<RefCell<Option<web_sys::HtmlTextAreaElement>>> = use_hook(|| Rc::new(RefCell::new(None)));
    // Where the next dictation goes in (the box and selection range as they were when dictation started).
    let mut anchor = use_signal(|| None::<crate::dictation_queue::DictationAnchor>);
    // Hold to talk: the run of spaces being typed, and whether it turned into dictation.
    let mut run = use_signal(|| None::<Run>);
    let mut hold_talking = use_signal(|| false);
    // Whether the box ever had focus (the page's hold puts words at its end until it has).
    let mut focused_once = use_signal(|| false);
    // Safe-Share: whether the box has the focus (what is typed shows as typed only while it does).
    let mut box_focused = use_signal(|| false);
    // Where the caret should sit after dictated words went in (bytes), so the box shows that line.
    let caret = use_signal(|| None::<usize>);
    // Optional selection range `(start_byte, end_byte)` to restore after cancelling dictation over a highlight.
    let sel_restore = use_signal(|| None::<(usize, usize)>);
    // Last committed `SessionLog::dictation_caret.seq` applied by this composer instance
    let mut last_applied_seq = use_signal(|| 0u64);
    // Last user-observed `(sel_start_utf16, sel_end_utf16, text_utf16_len)` captured BEFORE Dioxus's
    // controlled `value` DOM patch runs.
    let mut last_user_sel = use_signal(|| None::<(u32, u32, u32)>);
    {
        let sid_key = session.as_ref().map(|s| s.0.to_string());
        let mut prev_sid = use_signal(|| sid_key.clone());
        use_effect(use_reactive!(|sid_key| {
            if *prev_sid.peek() != sid_key {
                prev_sid.set(sid_key);
                last_applied_seq.set(0);
                last_user_sel.set(None);
            }
        }));
    }
    let enabled = session.is_some();
    // The same, read live by the page's hold-Space listeners and their coroutine. Those are made once,
    // when the composer mounts, so a plain `enabled` there stays what it was then: a pane restored
    // with a shut-down chat and then started kept "disabled" there, and holding Space over it stopped
    // at "keep holding…".
    let live_enabled = use_hook(|| Rc::new(std::cell::Cell::new(enabled)));
    live_enabled.set(enabled);
    // The most the agent takes of one image (Claude's 10 MB), read by the attachments' coroutine.
    let image_limit = agent.as_ref().and_then(|a| crate::agents::image_limit(a.0));
    let live_limit = use_hook(|| Rc::new(std::cell::RefCell::new(image_limit.clone())));
    *live_limit.borrow_mut() = image_limit;
    // Dictation on or off (Settings): off, Space is a space and the microphone is off.
    let dictation_on = try_use_context::<crate::prefs::PrefsCtx>().is_none_or(|p| p.state.read().settings.switches.dictation);
    let live_dictation = use_hook(|| Rc::new(std::cell::Cell::new(dictation_on)));
    live_dictation.set(dictation_on);
    // `dictation-fast-start` flag + live hotkey & unfocused instant-Space prefs.
    let fast_start = crate::agents::on(wire::devflags::DICTATION_FAST_START);
    let live_fast_start = use_hook(|| Rc::new(std::cell::Cell::new(fast_start)));
    live_fast_start.set(fast_start);
    let dictation_hotkey = try_use_context::<crate::prefs::PrefsCtx>()
        .map(|p| p.state.read().settings.dictation_hotkey.clone())
        .unwrap_or_default();
    let live_hotkey = use_hook(|| Rc::new(RefCell::new(dictation_hotkey.clone())));
    *live_hotkey.borrow_mut() = dictation_hotkey.clone();
    let instant_unfocused_space = try_use_context::<crate::prefs::PrefsCtx>()
        .is_none_or(|p| p.state.read().settings.dictation_instant_unfocused_space);
    let live_instant_space = use_hook(|| Rc::new(std::cell::Cell::new(instant_unfocused_space)));
    live_instant_space.set(instant_unfocused_space);
    // Monotonic token for Trigger C (`220 ms` in-box hold-Space timer).
    let box_hold_seq = use_hook(|| Rc::new(std::cell::Cell::new(0u64)));
    // Where dictation goes (Settings › Dictation); with nothing chosen the microphone asks for a model.
    let dictation_chosen = try_use_context::<crate::prefs::PrefsCtx>().is_none_or(|p| wire::SpeechTo::of(&p.state.read().settings).chosen());
    let running = matches!(turn, TurnState::Running | TurnState::Stopping);
    // The page's first Escape on this chat while it works: "Esc again to stop all" above the
    // box until the second press or the second runs out.
    let esc_armed = try_use_context::<crate::esc::EscArmed>();
    let esc_again = (matches!(turn, TurnState::Running) || held_open || others_working)
        && esc_armed.is_some_and(|e| e.0.read().as_ref().is_some_and(|a| Some(&a.session) == session.as_ref()));

    // Restore original text and selection after cancelling or discarding dictation. When `text`
    // already equals `anc.orig`, calling `text.set(...)` is a reactive no-op that would leave a
    // pending `sel_restore` behind until the user's next edit; apply the DOM range directly in
    // that case and clear pending selection state.
    let restore_selection_text = {
        let area_r = area.clone();
        move |anc: crate::dictation_queue::DictationAnchor| {
            let start = crate::dictation_queue::clamp_char_boundary(&anc.orig, anc.start);
            let end = crate::dictation_queue::clamp_char_boundary(&anc.orig, anc.end).max(start);
            if text.peek() != anc.orig {
                let mut sr = sel_restore;
                sr.set(Some((start, end)));
                text.set(anc.orig);
            } else {
                let mut sr = sel_restore;
                if sr.peek().is_some() {
                    sr.set(None);
                }
                let mut c = caret;
                if c.peek().is_some() {
                    c.set(None);
                }
                let masked = crate::safeshare::on() && !*box_focused.peek();
                if !masked {
                    if let Some(a) = area_r.borrow().as_ref() {
                        let u_start = anc.orig[..start].encode_utf16().count() as u32;
                        let u_end = anc.orig[..end].encode_utf16().count() as u32;
                        let total_utf16 = anc.orig.encode_utf16().count() as u32;
                        let _ = a.set_selection_range(u_start, u_end);
                        let mut cur = cursor;
                        cur.set(start);
                        let mut lus = last_user_sel;
                        lus.set(Some((u_start, u_end, total_utf16)));
                    }
                }
            }
        }
    };

    // The words so far go in at the cursor, replacing the last ones. Finished words are taken once
    // (`DictationTaken`), so a box put on the page later never sees them (a box put back
    // after another tab put a dictated prompt already sent in again).
    // Under `dictation-queue`: strict single-writer separation:
    // - `composer.rs` handles ONLY live interim preview while `d.listening && !d.done`, and reverts
    //   to `orig` ONLY on explicit `d.discarded` (never on `Recording -> Transcribing`).
    // - `main.rs::drain_session_queue` is the sole final committer into `log.edit_draft(...)`.
    {
        let d = dictation.clone();
        let area = area.clone();
        let restore_selection_text = restore_selection_text.clone();
        use_effect(use_reactive!(|d| {
            let queue_on = crate::dictation_queue::dictation_queue_flag();
            if queue_on {
                if d.listening && !d.done {
                    if !d.text.is_empty() {
                        if let Some((anc, g)) = base_get() {
                            if g == d.generation {
                                let (next_text, next_caret) = crate::dictation_queue::splice_range(
                                    &anc.orig, anc.start, anc.end, &d.text,
                                );
                                let mut c = caret;
                                c.set(Some(next_caret));
                                text.set(next_text);
                            }
                        }
                    }
                } else if d.discarded {
                    if let Some((anc, g)) = base_get() {
                        if g == d.generation {
                            restore_selection_text(anc);
                            base_set(None);
                        }
                    }
                }
                return;
            }
            if d.listening || d.done {
                let anc = match base_get() {
                    Some((anc, g)) if g == d.generation => anc,
                    _ => {
                        let mut an = anchor;
                        let anc = match an.peek().clone() {
                            Some(a) => a,
                            None => {
                                let orig = text.peek();
                                capture_selection(&area, &orig, true)
                            }
                        };
                        an.set(None);
                        base_set(Some((anc.clone(), d.generation)));
                        anc
                    }
                };
                if d.text.trim().is_empty() {
                    restore_selection_text(anc);
                } else {
                    let (next_text, next_caret) = crate::dictation_queue::splice_range(
                        &anc.orig, anc.start, anc.end, &d.text,
                    );
                    let mut c = caret;
                    c.set(Some(next_caret));
                    text.set(next_text);
                }
                if d.done {
                    base_set(None);
                    // Taken: the words are in the chat's draft now, and nowhere else.
                    on_intent.call(ChatIntent::DictationTaken { generation: d.generation });
                }
            } else {
                // Thrown away (Esc, from anywhere): the box goes back to what it held.
                if let Some((anc, g)) = base_get() {
                    if g == d.generation {
                        restore_selection_text(anc);
                        base_set(None);
                    }
                }
            }
        }));
    }

    // The box's corner always shows the chat's icon: the one chosen, else its agent's.
    let agent_kind = agent.as_ref().map(|a| a.0);
    // Whether the box shows an icon: the box is measured again when it comes or goes.
    let has_icon = icon.is_some() || agent_kind.is_some();
    let mut icon_on = use_signal(|| has_icon);
    use_effect(use_reactive!(|has_icon| {
        if *icon_on.peek() != has_icon {
            icon_on.set(has_icon);
        }
    }));
    // The box grows with its text, up to 40% of the window, then scrolls inside; the dictated line
    // stays in view. Normal single-line typing skips the 3-reflow measurement round-trip completely;
    // any pane width resize invalidates the cached cap via `onresize` on the textarea.
    let mut resize_state = use_hook(|| CopyValue::new(ComposerResizeState::default()));
    let mut resize_epoch = use_signal(|| 0u32);
    {
        let area = area.clone();
        use_effect(move || {
            let icon_now = icon_on();
            let _ = resize_epoch();
            let t = text.get();
            let committed = bound_to.read().and_then(|l| (l.dictation_caret)());
            let Some(a) = area.borrow().clone() else { return };
            let masked = crate::safeshare::on() && !*box_focused.peek();
            // Keep mounted `<textarea>` DOM in sync whenever `main.rs` commits queued dictation into `log.draft`.
            if !masked && a.value() != t {
                a.set_value(&t);
            }
            let st = *resize_state.peek();
            let icon_changed = !st.measured || st.last_icon_on != icon_now;
            let skip_measure = st.measured
                && can_skip_resize_measure(&t, st.single_line, icon_changed, st.safe_ascii_cap);
            if !skip_measure {
                let max = web_sys::window().and_then(|w| w.inner_height().ok()).and_then(|h| h.as_f64()).unwrap_or(800.0) * 0.4;
                // Measured with the box's frame held at its current height, so the page above never
                // sees it collapse (that would move the thread's scroll for a moment).
                let frame = a.parent_element();
                if let Some(f) = &frame {
                    let _ = f.set_attribute("style", &format!("min-height: {}px", f.get_bounding_client_rect().height()));
                }
                let _ = a.set_attribute("style", "height: auto");
                let h = (a.scroll_height() as f64).min(max);
                let _ = a.set_attribute("style", &format!("height: {h}px"));
                if let Some(f) = &frame {
                    let _ = f.remove_attribute("style");
                }
                let width_px = a.client_width() as f64;
                let cap = single_line_ascii_cap(width_px);
                let mut next = st;
                next.measured = true;
                next.last_icon_on = icon_now;
                next.last_width_px = width_px.round() as i32;
                if cap > 0 {
                    next.safe_ascii_cap = cap;
                }
                // Record the baseline single-line height when empty or clearly single-line.
                if !t.contains('\n') && (t.is_empty() || (t.is_ascii() && t.len() <= next.safe_ascii_cap)) {
                    if next.single_line_h <= 0.0 || icon_changed || h <= next.single_line_h + 1.0 {
                        next.single_line_h = h;
                    }
                    next.single_line = h <= next.single_line_h + 1.0;
                } else {
                    next.single_line = next.single_line_h > 0.0 && h <= next.single_line_h + 1.0;
                }
                resize_state.set(next);
            }
            let mut c = caret;
            let mut sr = sel_restore;
            let local_pending = *c.peek();
            let local_sel_restore = *sr.peek();
            let mut committed_to_apply: Option<crate::model::DictationCaret> = None;
            if let Some(dc) = committed {
                if dc.seq > *last_applied_seq.peek() {
                    last_applied_seq.set(dc.seq);
                    committed_to_apply = Some(dc);
                }
            }
            if masked {
                if local_pending.is_some() {
                    c.set(None);
                }
                if local_sel_restore.is_some() {
                    sr.set(None);
                }
                return;
            }
            let total_utf16 = t.encode_utf16().count() as u32;
            let apply_sel = |start_raw: usize, end_raw: usize| {
                let start = crate::dictation_queue::clamp_char_boundary(&t, start_raw);
                let end = crate::dictation_queue::clamp_char_boundary(&t, end_raw).max(start);
                let u_start = t[..start].encode_utf16().count() as u32;
                let u_end = t[..end].encode_utf16().count() as u32;
                let _ = a.set_selection_range(u_start, u_end);
                let mut cur = cursor;
                cur.set(start);
                let mut lus = last_user_sel;
                lus.set(Some((u_start, u_end, total_utf16)));
                // Scroll so the line holding the caret is near the bottom of the box.
                let lines_before = t[..end].matches('\n').count() as f64 + (t[..end].len() as f64 / 90.0);
                let total = t.matches('\n').count() as f64 + (t.len() as f64 / 90.0) + 1.0;
                let target = if end >= t.len() { a.scroll_height() as f64 } else { (a.scroll_height() as f64 * (lines_before + 1.0) / total) - a.client_height() as f64 + 24.0 };
                a.set_scroll_top(target.max(0.0) as i32);
            };
            // Prioritize a freshly committed dictation caret (`committed_to_apply`) over any stale
            // interim `local_pending` so a same-flush partial+final commit never drops the final offset.
            if let Some(dc) = committed_to_apply {
                if local_pending.is_some() {
                    c.set(None);
                }
                if local_sel_restore.is_some() {
                    sr.set(None);
                }
                let is_focused = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.active_element())
                    .is_some_and(|el| {
                        let node_a: &web_sys::Node = a.as_ref();
                        let node_el: &web_sys::Node = el.as_ref();
                        node_a == node_el
                    });
                // preserve a focused user's manually moved mid-draft selection
                // when a background queued clip appends to the end of the draft.
                if !dc.spliced_at_anchor && is_focused {
                    let prev_sel = *last_user_sel.peek();
                    if let Some((sel_s, sel_e, old_len)) = prev_sel {
                        if sel_s < old_len {
                            let s = sel_s.min(total_utf16);
                            let e = sel_e.min(total_utf16);
                            let _ = a.set_selection_range(s, e);
                            let mut cur = cursor;
                            cur.set(crate::dictation_queue::utf16_to_byte_offset(&t, s as usize));
                            let mut lus = last_user_sel;
                            lus.set(Some((s, e, total_utf16)));
                            return;
                        }
                    }
                }
                apply_sel(dc.byte_offset, dc.selection_end);
            } else if let Some((s, e)) = local_sel_restore {
                sr.set(None);
                if local_pending.is_some() {
                    c.set(None);
                }
                apply_sel(s, e);
            } else if let Some(at) = local_pending {
                c.set(None);
                apply_sel(at, at);
            }
        });
    }

    let menu = {
        let t = text.get();
        if let Some(rest) = t.strip_prefix('/').filter(|r| !r.contains(' ')) {
            let mut items: Vec<(String, String, bool)> = commands
                .iter()
                .filter(|c| c.name.starts_with(rest))
                .map(|c| (c.name.clone(), c.description.clone(), false))
                .collect();
            items.extend(CHAT_COMMANDS.iter().filter(|(n, _)| n.starts_with(rest) && (*n != "review" || reviews)).map(|(n, d)| (n.to_string(), d.to_string(), true)));
            if items.is_empty() { Menu::None } else { Menu::Slash(items) }
        } else if let Some((start, _)) = at::at_word(&t, cursor()).filter(|(st, _)| at_closed() != Some(*st)) {
            let q = &t[start + 1..cursor().max(start + 1).min(t.len())];
            let (dir, seg) = at::split_query(q);
            match listing.read().get(&dir) {
                Some(Ok(es)) => Menu::Paths { dir: dir.clone(), items: at::rank(&seg, es, 60), note: None },
                Some(Err(e)) => Menu::Paths { dir: dir.clone(), items: vec![], note: Some(e.clone()) },
                None => Menu::Paths { dir: dir.clone(), items: vec![], note: Some("reading…".into()) },
            }
        } else {
            Menu::None
        }
    };
    let menu_len = match &menu {
        Menu::Slash(v) => v.len(),
        Menu::Paths { items, .. } => items.len(),
        Menu::None => 0,
    };
    let menu_open = !matches!(menu, Menu::None);
    // The folder `@` is listing, asked of the host once per folder while the word is open.
    let want_dir = match &menu {
        Menu::Paths { dir, .. } => Some(dir.clone()),
        _ => None,
    };
    {
        let call = try_use_context::<super::widgets::GitCall>();
        let folder = folder.clone();
        use_effect(use_reactive!(|want_dir| {
            let Some(dir) = want_dir else {
                if !listing.peek().is_empty() {
                    listing.set(HashMap::new());
                }
                return;
            };
            if listing.peek().contains_key(&dir) || folder.is_empty() {
                return;
            }
            let Some(call) = call.clone() else { return };
            let folder = folder.clone();
            spawn(async move {
                let got = super::widgets::ask::<Vec<PathEntry>>(&call, wire::GitRequest::List { folder, dir: dir.clone() }).await;
                listing.write().insert(dir, got);
            });
        }));
    }
    // The tray follows the text: an image whose token is gone goes too.
    use_effect(move || {
        let t = text.get();
        let now = images.peek();
        let kept = at::live(&t, &now);
        if kept.len() != now.len() {
            images.set(kept);
        }
    });
    let agent_name = agent.as_ref().map(|a| a.1.clone()).unwrap_or_else(|| "This agent".into());
    let held = at::held_why(caps.as_ref(), &agent_name, images.with(|v| v.len()), &files.get());
    let no_images = held.clone().filter(|_| !images.with(|v| v.is_empty()) && caps.as_ref().is_some_and(|c| !c.image));

    // A rewind being made in this chat: the chat it is for.
    let rewinding = log.filter(|l| l.rewind.read().is_some()).map(|l| l.entry.peek().session_id.clone());
    let sid = session.clone();
    let listening_now = dictation.listening;
    let dictation_has_err = dictation.error.is_some();
    let mut listening_sig = use_signal(|| listening_now);
    let mut dictation_err_sig = use_signal(|| dictation_has_err);
    use_effect(use_reactive!(|listening_now, dictation_has_err| {
        if *listening_sig.peek() != listening_now {
            listening_sig.set(listening_now);
        }
        if *dictation_err_sig.peek() != dictation_has_err {
            dictation_err_sig.set(dictation_has_err);
        }
    }));
    let untold = queue.iter().enumerate().filter(|(i, _)| !queue_mid.get(*i).copied().unwrap_or(false)).count();
    let send_held = held.is_some();
    let send_folder = folder.clone();
    let send_caps = caps.clone();
    let emit_send = use_callback(move |_: ()| {
        let t = text.get().trim().to_owned();
        let Some(s) = sid.clone() else { return };
        if t.is_empty() {
            // An empty box with messages queued: tell the running turn now. The host tells
            // the supervisor, or says why it can't; nothing is stopped.
            if running && untold > 0 {
                on_intent.call(ChatIntent::TellNow { session_id: s });
            }
            return;
        }
        // An agent that can't take what is attached: held, with the reason above the box.
        if send_held {
            return;
        }
        let live_images = at::live(&t, &images.peek());
        let blocks = at::blocks(&t, &live_images, &files.peek(), &at::refs_in(&t, &refs.peek()), &send_folder, send_caps.as_ref());
        if running {
            on_intent.call(ChatIntent::Queue { session_id: s, text: t, blocks });
        } else if blocks.is_empty() {
            on_intent.call(ChatIntent::Prompt { session_id: s, text: t });
        } else {
            on_intent.call(ChatIntent::PromptWith { session_id: s, text: t, blocks });
        }
        // Emptied in one write, so another window never sees the text without its pictures.
        fields.edit(|d| *d = crate::drafts::Draft::default());
        att_note.set(None);
        recall_set(None);
        // Clear `dictation_base` and any pending `dictation_caret` on Send so any still-transcribing
        // clip appends cleanly into the fresh next draft rather than restoring pre-send text.
        base_set(None);
        let bound_log = *bound_to.peek();
        if let Some(l) = bound_log {
            let mut dc = l.dictation_caret;
            let has_dc = dc.peek().is_some();
            if has_dc {
                dc.set(None);
            }
        }
        last_user_sel.set(None);
    });
    let send = use_callback(move |_: ()| {
        // If the user already released push-to-talk and pressed Enter during the brief keyup
        // debounce window, finalize stop right away so Enter is not lost and pends cleanly.
        let releasing = listening_now && run.peek().as_ref().is_some_and(|r| r.ups && r.phase == Phase::Listening);
        if releasing {
            run.set(None);
            hold_talking.set(false);
            on_intent.call(ChatIntent::StopDictation { discard: false });
        }
        let pending_n = (*bound_to.peek()).map(|l| *l.dictation_pending.peek()).unwrap_or(0);
        let effective_listening = listening_now && !releasing;
        let effective_pending = if releasing { pending_n.max(1) } else { pending_n };
        match crate::dictation_queue::decide_send(effective_listening, effective_pending) {
            crate::dictation_queue::SendAction::IgnoreWhileListening => return,
            crate::dictation_queue::SendAction::SendNow => {
                pending_send.set(false);
                pending_send_note.set(None);
                emit_send.call(());
            }
            crate::dictation_queue::SendAction::DeferUntilTranscribed => {
                if send_held || *pending_send.peek() {
                    return;
                }
                pending_send.set(true);
                pending_send_note.set(None);
                let g = pending_send_gen.peek().wrapping_add(1);
                pending_send_gen.set(g);
                spawn(async move {
                    crate::clock::sleep_ms(crate::dictation_queue::PENDING_SEND_TIMEOUT_MS).await;
                    if *pending_send.peek() && *pending_send_gen.peek() == g {
                        pending_send.set(false);
                        pending_send_note.set(Some(
                            "Dictation took too long — automatic send was cancelled; your draft is untouched.".into(),
                        ));
                    }
                });
            }
        }
    });
    // Flush deferred send the instant in-flight transcription commits.
    use_effect(move || {
        if !pending_send() {
            return;
        }
        let listening = listening_sig();
        let bound_log = bound_to();
        let pending_n = bound_log.map(|l| (l.dictation_pending)()).unwrap_or(0);
        let has_err = dictation_err_sig() || bound_log.is_some_and(|l| l.dictation_error.read().is_some());
        let has_text = !text.get().trim().is_empty();
        match crate::dictation_queue::resolve_pending_send(listening, pending_n, has_err, has_text) {
            crate::dictation_queue::PendingSendResolution::KeepWaiting => {}
            crate::dictation_queue::PendingSendResolution::Cancel => {
                pending_send.set(false);
            }
            crate::dictation_queue::PendingSendResolution::FlushNow => {
                pending_send.set(false);
                pending_send_note.set(None);
                emit_send.call(());
            }
        }
    });

    // What came in by paste, drop or the picker: images go to the tray with their token
    // at the cursor; other files become chips; files given only by path are asked of the host.
    let incoming = {
        let call = try_use_context::<super::widgets::GitCall>();
        let folder = folder.clone();
        let co_area = area.clone();
        let up_session = session.as_ref().map(|s| s.0.to_string()).unwrap_or_default();
        let limit = live_limit.clone();
        use_coroutine(move |mut rx: UnboundedReceiver<Incoming>| {
            let limit = limit.clone();
            let call = call.clone();
            let folder = folder.clone();
            let area = co_area.clone();
            let up_session = up_session.clone();
            async move {
                use futures::StreamExt;
                // One image into the tray with its token at the cursor: one edit of the draft
                // so no other window ever sees the one without the other.
                let mut put = move |img: DraftImage| {
                    let at_ = *cursor.peek();
                    let mut pos = None;
                    fields.edit(|d| pos = Some(crate::drafts::add_image(d, img, at_)));
                    if let Some(pos) = pos {
                        let mut c = caret;
                        c.set(Some(pos));
                        cursor.set(pos);
                    }
                };
                while let Some(inc) = rx.next().await {
                    let mut notes: Vec<String> = Vec::new();
                    let mut by_path: Vec<String> = Vec::new();
                    // `@` picked a file by its full path: in the folder it is an `@` reference;
                    // elsewhere a chip that asks.
                    if let (Some((start, end, path)), Some(call)) = (inc.at_pick.clone(), call.as_ref()) {
                        match super::widgets::ask::<Vec<wire::AttachFile>>(call, wire::GitRequest::Attach { folder: folder.clone(), paths: vec![path.clone()] }).await {
                            Ok(found) => {
                                let t = text.peek();
                                let (start, end) = (start.min(t.len()), end.min(t.len()));
                                for a in found {
                                    if let Some(e) = a.error {
                                        notes.push(format!("{}: {e}", a.name));
                                    } else if let Some(rel) = a.rel.clone() {
                                        let word = format!("@{rel} ");
                                        let new = format!("{}{word}{}", &t[..start], t[end..].trim_start());
                                        let pos = start + word.len();
                                        let mut r = refs.peek();
                                        if !r.contains(&rel) {
                                            r.push(rel);
                                        }
                                        refs.set(r);
                                        let mut c = caret;
                                        c.set(Some(pos));
                                        cursor.set(pos);
                                        text.set(new);
                                    } else {
                                        let new = format!("{}{}", &t[..start], t[end..].trim_start());
                                        cursor.set(start);
                                        let mut c = caret;
                                        c.set(Some(start));
                                        text.set(new);
                                        files.update(|v| v.push(DraftFile { name: a.name, size: a.size, mime: a.mime, abs: Some(a.path), rel: None, text: None, way: at::FileWay::Choose, ..Default::default() }));
                                    }
                                }
                            }
                            Err(e) => notes.push(format!("could not attach: {e}")),
                        }
                    }
                    let names_of_uris: Vec<(String, String)> = inc
                        .uris
                        .iter()
                        .map(|u| (u.rsplit('/').next().unwrap_or("").replace("%20", " "), u.clone()))
                        .collect();
                    let mut used_uris: Vec<String> = Vec::new();
                    for f in &inc.files {
                        let name = f.name();
                        let mime = f.type_();
                        let size = f.size() as u64;
                        let uri = names_of_uris.iter().find(|(n, _)| *n == name).map(|(_, u)| u.clone());
                        if let Some(u) = &uri {
                            used_uris.push(u.clone());
                        }
                        if wire::image_ext(&mime).is_some() {
                            // Pasted, or dropped without a path: rescaled. Attached (the picker, a
                            // path): full size.
                            let shrink = !inc.picked && uri.is_none();
                            let label = if name.is_empty() { "the pasted image".to_owned() } else { name.clone() };
                            if !shrink && size > wire::MAX_IMAGE {
                                notes.push(format!("{label} is over {} MB", wire::MAX_IMAGE / 1024 / 1024));
                                continue;
                            }
                            let got = if shrink { shrink_image(f, &mime).await } else { full_image(f, &mime).await };
                            match got {
                                Ok(p) => match keep_for_tray(call.as_ref(), &folder, &up_session, limit.borrow().clone(), p, name).await {
                                    Ok(img) => put(img),
                                    Err(e) => notes.push(format!("could not keep {label}, so it is not in the message: {e}")),
                                },
                                Err(e) => notes.push(format!("could not keep {label}, so it is not in the message: {e}")),
                            }
                        } else if let Some(u) = uri {
                            // A path: the host says where it is and reads what it may.
                            by_path.push(u);
                        } else if size > wire::MAX_UPLOAD {
                            notes.push(format!("{name} is over {} MB: copy it into the folder yourself and point at it with @", wire::MAX_UPLOAD / 1024 / 1024));
                        } else {
                            // No path (the usual drop under Wayland): its bytes go to the host, kept
                            // with the chat; the chip asks Attach or Copy into this folder.
                            let text_of = if size <= wire::MAX_EMBED && (mime.is_empty() || mime.starts_with("text/") || mime == "application/json") { file_text(f).await } else { None };
                            let data = data_url(f).await.and_then(|d| d.split_once(',').map(|(_, b)| b.to_owned()));
                            let mime = if mime.is_empty() { if text_of.is_some() { "text/plain".to_owned() } else { "application/octet-stream".to_owned() } } else { mime };
                            match (data, call.as_ref()) {
                                (Some(data), Some(call)) if !folder.is_empty() => {
                                    match super::widgets::ask::<wire::Uploaded>(call, wire::GitRequest::Upload { folder: folder.clone(), session: up_session.clone(), name: name.clone(), mime: mime.clone(), data: data.clone() }).await {
                                        Ok(u) => files.update(|v| v.push(DraftFile { name, size, mime, text: text_of, blob: Some(data), upload: Some(u.id), way: at::FileWay::Choose, ..Default::default() })),
                                        Err(e) => notes.push(format!("{name}: {e}")),
                                    }
                                }
                                _ => notes.push(format!("{name}: the browser could not read it")),
                            }
                        }
                    }
                    for (_, u) in &names_of_uris {
                        if !used_uris.contains(u) && !by_path.contains(u) {
                            by_path.push(u.clone());
                        }
                    }
                    if !by_path.is_empty() {
                        match &call {
                            Some(call) if !folder.is_empty() => {
                                match super::widgets::ask::<Vec<wire::AttachFile>>(call, wire::GitRequest::Attach { folder: folder.clone(), paths: by_path }).await {
                                    Ok(found) => {
                                        for a in found {
                                            if let Some(e) = a.error {
                                                notes.push(format!("{}: {e}", a.name));
                                            } else if let Some(data) = a.image {
                                                // By its path: attached, full size.
                                                let p = Prepared { mime: a.mime, data, w: 0, h: 0, from: None };
                                                let label = a.name.clone();
                                                match keep_for_tray(Some(call), &folder, &up_session, limit.borrow().clone(), p, a.name).await {
                                                    Ok(img) => put(img),
                                                    Err(e) => notes.push(format!("could not keep {label}, so it is not in the message: {e}")),
                                                }
                                            } else if !files.peek().iter().any(|f| f.abs.as_deref() == Some(a.path.as_str())) {
                                                // Outside the folder, it asks: Copy or Let the agent read it there.
                                                let way = if a.rel.is_some() { at::FileWay::Ready } else { at::FileWay::Choose };
                                                files.update(|v| v.push(DraftFile { name: a.name, size: a.size, mime: a.mime, abs: Some(a.path), rel: a.rel, text: a.text, way, ..Default::default() }));
                                            }
                                        }
                                    }
                                    Err(e) => notes.push(format!("could not attach: {e}")),
                                }
                            }
                            _ => notes.push("could not attach: no folder for this chat".into()),
                        }
                    }
                    att_note.set(if notes.is_empty() { None } else { Some(notes.join(" · ")) });
                    if let Some(a) = area.borrow().as_ref() {
                        let _ = a.focus();
                    }
                }
            }
        })
    };
    let choose = {
        let menu = menu.clone();
        let sid = session.clone();
        use_callback(move |i: usize| match &menu {
            Menu::Slash(items) => {
                if let Some((name, _, ours)) = items.get(i) {
                    if *ours {
                        text.set(String::new());
                        match (name.as_str(), sid.clone()) {
                            ("new", _) => on_intent.call(ChatIntent::OpenPicker),
                            ("stop", Some(s)) => on_intent.call(ChatIntent::Cancel { session_id: s }),
                            ("review", Some(s)) => on_intent.call(ChatIntent::OpenReview { session_id: s }),
                            ("shutdown", Some(s)) => on_intent.call(ChatIntent::ShutdownChat { session_id: s, confirmed: false }),
                            ("archive", Some(s)) => on_intent.call(ChatIntent::ArchiveChat { session_id: s, confirmed: false }),
                            _ => {}
                        }
                    } else {
                        text.set(format!("/{name} "));
                    }
                }
            }
            Menu::Paths { dir, items, .. } => {
                if let Some(e) = items.get(i) {
                    let t = text.peek();
                    let Some((start, end)) = at::at_word(&t, *cursor.peek()) else { return };
                    // A folder continues the walk; a file ends it with a space.
                    let path = format!("{dir}{}", e.name);
                    if !e.dir && (dir.starts_with('/') || dir.starts_with('~')) {
                        // A file by its full path: the host says whether it is in the folder.
                        incoming.send(Incoming { files: vec![], uris: vec![], at_pick: Some((start, end, path)), picked: false });
                        picked.set(0);
                        return;
                    }
                    let word = if e.dir { format!("@{path}/") } else { format!("@{path} ") };
                    let tail = &t[end..];
                    let tail = if !e.dir && tail.starts_with(' ') { &tail[1..] } else { tail };
                    let new = format!("{}{word}{tail}", &t[..start]);
                    let pos = start + word.len();
                    if !e.dir {
                        let mut r = refs.peek();
                        if !r.contains(&path) {
                            r.push(path);
                        }
                        refs.set(r);
                    }
                    let mut c = caret;
                    c.set(Some(pos));
                    cursor.set(pos);
                    picked.set(0);
                    text.set(new);
                }
            }
            Menu::None => {}
        })
    };

    let cycle_session = session.clone();
    let cycle_modes = modes.clone();
    let cycle_options = options.clone();
    let stop_session = session.clone();
    let listening = dictation.listening;
    // Accept all in this chat is on here (`accept-all-in-this-chat`): the chip shows, and the hints give way first.
    let chip_on = session.as_ref().is_some_and(|s| crate::perms::accepting_all(&s.0));
    // Seconds since listening began, for the label.
    let mut started = use_hook(|| CopyValue::new(None::<f64>));
    let mut now = use_signal(js_sys::Date::now);
    if listening && started.peek().is_none() {
        started.set(Some(js_sys::Date::now()));
    } else if !listening && started.peek().is_some() {
        started.set(None);
    }
    use_future(move || async move {
        loop {
            crate::clock::sleep_ms(500).await;
            if started.peek().is_some() {
                now.set(js_sys::Date::now());
            }
        }
    });
    let elapsed = (*started.peek()).map(|s| ((now() - s).max(0.0) / 1000.0) as u64).unwrap_or(0);
    let level_bars = (dictation.level * 12.0).round() as usize;
    // Hold Space anywhere over the open session (thread, header, composer) with no text field
    // focused: it dictates into this composer. The page's Space keydowns are the only signal there
    // (no box, no input stream), so the hold comes from them: a keydown, the first repeat within
    // 700 ms ("keep holding…"), the next within 120 ms (listening). Some keyboards repeat as
    // keyup + keydown every 25 ms, so a keyup ends it only if no keydown follows within 100 ms;
    // 150 ms without a keydown ends it too. A tap does nothing; none of these keys reach the page.
    {
        let area = area.clone();
        let focused_once = focused_once;
        let doc_holding = use_hook(|| Rc::new(std::cell::Cell::new(false)));
        let flag = doc_holding.clone();
        let rx_area = area.clone();
        let rx_enabled = live_enabled.clone();
        let rx_instant_space = live_instant_space.clone();
        let doc_rx = use_coroutine(move |mut rx: UnboundedReceiver<DocKey>| {
            let area = rx_area.clone();
            let flag = flag.clone();
            let enabled = rx_enabled.clone();
            let instant_space = rx_instant_space.clone();
            async move {
                use futures::StreamExt;
                let mut end = {
                    let area = area.clone();
                    let flag = flag.clone();
                    move |discard: bool| {
                        run.set(None);
                        flag.set(false);
                        if *hold_talking.peek() {
                            hold_talking.set(false);
                            on_intent.call(ChatIntent::StopDictation { discard });
                        }
                        // Then the box has focus, to edit or press Enter (never steal focus on brief discarded tap).
                        if !discard {
                            if let Some(a) = area.borrow().as_ref() {
                                let _ = a.focus();
                            }
                        }
                    }
                };
                while let Some(k) = rx.next().await {
                    match k {
                        DocKey::Lost => {
                            if *hold_talking.peek() {
                                end(false);
                            } else {
                                run.set(None);
                                flag.set(false);
                            }
                        }
                        DocKey::Esc => {
                            if *pending_send.peek() {
                                pending_send.set(false);
                                pending_send_note.set(None);
                            }
                            if *hold_talking.peek() {
                                end(true);
                            } else {
                                run.set(None);
                                flag.set(false);
                            }
                        }
                        DocKey::ChordStart { now, in_box } => {
                            if !enabled.get() {
                                flag.set(false);
                                continue;
                            }
                            // Rapid follow-up press within the 40 ms release debounce window:
                            // finalize the released prior clip synchronously instead of dropping
                            // the new hotkey press!
                            if *hold_talking.peek() {
                                let prior_released = run.peek().as_ref().is_some_and(|r| r.ups);
                                if prior_released {
                                    let too_brief = run
                                        .peek()
                                        .as_ref()
                                        .is_some_and(|r| (now - r.started_at) < FAST_BRIEF_TAP_MS);
                                    end(too_brief);
                                } else {
                                    flag.set(false);
                                    continue;
                                }
                            }
                            let orig = text.peek();
                            let anc = capture_selection(&area, &orig, in_box || *focused_once.peek());
                            anchor.set(Some(anc.clone()));
                            if crate::dictation_queue::dictation_queue_flag() {
                                base_set(Some((anc.clone(), 0)));
                            }
                            run.set(Some(Run {
                                orig: anc.orig,
                                pos: anc.start,
                                end: anc.end,
                                count: 1,
                                last: now,
                                started_at: now,
                                phase: Phase::Listening,
                                doc: true,
                                ups: false,
                                downs: 1,
                                trigger: TriggerKind::Chord,
                                deferred_space_replace: false,
                            }));
                            hold_talking.set(true);
                            flag.set(true);
                            on_intent.call(ChatIntent::StartDictation);
                            if !in_box {
                                if let Some(a) = area.borrow().as_ref() {
                                    a.scroll_into_view_with_bool(false);
                                }
                            }
                        }
                        DocKey::ChordDown(now) | DocKey::InstantSpaceDown(now) => {
                            let cur = run.peek().clone();
                            if let Some(mut r) = cur.filter(|r| r.doc && r.phase == Phase::Listening) {
                                r.last = now;
                                r.downs += 1;
                                run.set(Some(r));
                            }
                        }
                        DocKey::ChordKeyUp | DocKey::InstantSpaceUp => {
                            let r = run.peek().clone().filter(|r| r.doc);
                            let seen = r.as_ref().map(|r| r.downs);
                            if let Some(mut r) = r.filter(|r| !r.ups) {
                                r.ups = true;
                                run.set(Some(r));
                            }
                            let mut end = end.clone();
                            spawn(async move {
                                crate::clock::sleep_ms(FAST_RELEASE_DEBOUNCE_MS).await;
                                let r = run.peek().clone();
                                if let Some(r) = r {
                                    if r.doc && Some(r.downs) == seen {
                                        if r.phase == Phase::Listening {
                                            let too_brief = (js_sys::Date::now() - r.started_at) < FAST_BRIEF_TAP_MS;
                                            end(too_brief);
                                        } else {
                                            run.set(None);
                                        }
                                    }
                                }
                            });
                        }
                        DocKey::ChordModifierUp => {
                            let too_brief = run
                                .peek()
                                .as_ref()
                                .is_some_and(|r| (js_sys::Date::now() - r.started_at) < FAST_BRIEF_TAP_MS);
                            if *hold_talking.peek() {
                                end(too_brief);
                            } else {
                                run.set(None);
                                flag.set(false);
                            }
                        }
                        DocKey::InstantSpaceStart(now) => {
                            if !enabled.get() || !instant_space.get() || *hold_talking.peek() {
                                flag.set(false);
                                continue;
                            }
                            let orig = text.peek();
                            let anc = capture_selection(&area, &orig, *focused_once.peek());
                            anchor.set(Some(anc.clone()));
                            if crate::dictation_queue::dictation_queue_flag() {
                                base_set(Some((anc.clone(), 0)));
                            }
                            run.set(Some(Run {
                                orig: anc.orig,
                                pos: anc.start,
                                end: anc.end,
                                count: 1,
                                last: now,
                                started_at: now,
                                phase: Phase::Listening,
                                doc: true,
                                ups: false,
                                downs: 1,
                                trigger: TriggerKind::InstantSpace,
                                deferred_space_replace: false,
                            }));
                            hold_talking.set(true);
                            flag.set(true);
                            on_intent.call(ChatIntent::StartDictation);
                            if let Some(a) = area.borrow().as_ref() {
                                a.scroll_into_view_with_bool(false);
                            }
                        }
                        DocKey::Down(now) => {
                            let r = run.peek().clone();
                            match r {
                                Some(mut r) if r.doc && r.phase == Phase::Listening => {
                                    r.last = now;
                                    r.downs += 1;
                                    run.set(Some(r));
                                }
                                Some(mut r) if r.doc && instant_space.get() && now - r.last <= FIRST_REPEAT_MS => {
                                    let gap = now - r.last;
                                    r.count += 1;
                                    r.last = now;
                                    r.downs += 1;
                                    if r.count >= 3 && gap <= REPEAT_MS && enabled.get() && instant_space.get() && !*hold_talking.peek() {
                                        let anc = crate::dictation_queue::DictationAnchor::range(r.orig.clone(), r.pos, r.end);
                                        anchor.set(Some(anc.clone()));
                                        if crate::dictation_queue::dictation_queue_flag() {
                                            base_set(Some((anc, 0)));
                                        }
                                        r.phase = Phase::Listening;
                                        run.set(Some(r));
                                        hold_talking.set(true);
                                        flag.set(true);
                                        on_intent.call(ChatIntent::StartDictation);
                                        if let Some(a) = area.borrow().as_ref() {
                                            a.scroll_into_view_with_bool(false);
                                        }
                                        let mut end = end.clone();
                                        spawn(async move {
                                            loop {
                                                crate::clock::sleep_ms(50).await;
                                                let r = run.peek().clone();
                                                match r {
                                                    Some(r) if r.doc && r.phase == Phase::Listening => {
                                                        if !r.ups && js_sys::Date::now() - r.last > RELEASE_MS {
                                                            end(false);
                                                            break;
                                                        }
                                                    }
                                                    _ => break,
                                                }
                                            }
                                        });
                                    } else {
                                        if r.count == 2 {
                                            r.phase = Phase::Warm;
                                        }
                                        run.set(Some(r));
                                    }
                                }
                                _ => {
                                    if !instant_space.get() {
                                        run.set(None);
                                        flag.set(false);
                                        continue;
                                    }
                                    // A new press: the words will go at the box's cursor/selection, or at its end
                                    // if it never had focus.
                                    let orig = text.peek();
                                    let anc = capture_selection(&area, &orig, *focused_once.peek());
                                    run.set(Some(Run { orig: anc.orig, pos: anc.start, end: anc.end, count: 1, last: now, started_at: now, phase: Phase::Tap, doc: true, ups: false, downs: 1, trigger: TriggerKind::Legacy, deferred_space_replace: false }));
                                }
                            }
                        }
                        DocKey::Up => {
                            let r = run.peek().clone().filter(|r| r.doc);
                            let seen = r.as_ref().map(|r| r.downs);
                            if let Some(mut r) = r.filter(|r| !r.ups) {
                                r.ups = true;
                                run.set(Some(r));
                            }
                            let mut end = end.clone();
                            spawn(async move {
                                crate::clock::sleep_ms(RELEASE_DEBOUNCE_MS).await;
                                let r = run.peek().clone();
                                if let Some(r) = r {
                                    if r.doc && Some(r.downs) == seen {
                                        if r.phase == Phase::Listening {
                                            end(false);
                                        } else {
                                            run.set(None);
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            }
        });
        // On the page's one hold-Space listener (`hold_space`), which hands this composer the keys meant for
        // it: while it holds a dictation, or while its pane is under the pointer with no text field focused.
        let pane_for_keys = pane.clone();
        let registered = use_hook(|| {
            super::hold_space::register(super::hold_space::Entry {
                pane: pane_for_keys,
                area: area.clone(),
                holding: doc_holding.clone(),
                live: live_enabled.clone(),
                dictation_on: live_dictation.clone(),
                fast_start: live_fast_start.clone(),
                hotkey: live_hotkey.clone(),
                instant_unfocused_space: live_instant_space.clone(),
                send: Box::new(move |k| doc_rx.send(k)),
            })
        });
        use_drop(move || super::hold_space::unregister(registered));
    }
    // The box's own paste, drop and picker listeners, made once when it mounts.
    let listen_box = move |el: web_sys::Element| {
        use wasm_bindgen::closure::Closure;
        let paste = Closure::<dyn FnMut(web_sys::ClipboardEvent)>::new(move |ev: web_sys::ClipboardEvent| {
            if let Some(inc) = ev.clipboard_data().as_ref().and_then(incoming_of) {
                ev.prevent_default();
                incoming.send(inc);
            }
        });
        let _ = el.add_event_listener_with_callback("paste", paste.as_ref().unchecked_ref());
        paste.forget();
        let over = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
            let files = ev.data_transfer().is_some_and(|d| d.types().iter().any(|t| matches!(t.as_string().as_deref(), Some("Files" | "text/uri-list"))));
            if files {
                ev.prevent_default();
                if !*drag_over.peek() {
                    drag_over.set(true);
                }
            }
        });
        let _ = el.add_event_listener_with_callback("dragover", over.as_ref().unchecked_ref());
        let _ = el.add_event_listener_with_callback("dragenter", over.as_ref().unchecked_ref());
        over.forget();
        let leave = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
            // Only when the pointer leaves the box itself, not one of its children.
            let inside = ev.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).is_some_and(|n| ev.current_target().and_then(|c| c.dyn_into::<web_sys::Node>().ok()).is_some_and(|c| c.contains(Some(&n))));
            if !inside {
                drag_over.set(false);
            }
        });
        let _ = el.add_event_listener_with_callback("dragleave", leave.as_ref().unchecked_ref());
        leave.forget();
        let drop = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
            drag_over.set(false);
            if let Some(inc) = ev.data_transfer().as_ref().and_then(incoming_of) {
                ev.prevent_default();
                ev.stop_propagation();
                incoming.send(inc);
            }
        });
        let _ = el.add_event_listener_with_callback("drop", drop.as_ref().unchecked_ref());
        drop.forget();
    };
    let listen_picker = move |el: web_sys::Element| {
        use wasm_bindgen::closure::Closure;
        let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() else { return };
        let i2 = input.clone();
        let change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            let mut files = Vec::new();
            if let Some(list) = i2.files() {
                for i in 0..list.length() {
                    if let Some(f) = list.item(i) {
                        files.push(f);
                    }
                }
            }
            i2.set_value("");
            if !files.is_empty() {
                incoming.send(Incoming { files, uris: vec![], at_pick: None, picked: true });
            }
        });
        let _ = input.add_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        change.forget();
    };
    let picker: Rc<RefCell<Option<web_sys::HtmlInputElement>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let open_picker = {
        let picker = picker.clone();
        move || {
            if let Some(p) = picker.borrow().as_ref() {
                p.click();
            }
        }
    };
    let key_picker = open_picker.clone();
    let area_in = area.clone();
    let area_caret = area.clone();
    let area_click = area.clone();
    rsx! {
        div { class: "composer shrink-0 pb-1.5 px-3 @[640px]:px-5",
            div { class: if !enabled { "composer-box @container relative w-full border border-line rounded-xl bg-panel px-3 pt-2.5 pb-2 opacity-60" } else if drag_over() { "composer-box @container relative w-full border border-blue rounded-xl bg-blue/5 px-3 pt-2.5 pb-2 ring-2 ring-blue/40" } else { "composer-box @container relative w-full border border-line2 rounded-xl bg-panel px-3 pt-2.5 pb-2" },
                "data-drag": if drag_over() { "yes" } else { "no" },
                onmounted: move |e: MountedEvent| {
                    if let Some(x) = e.data().downcast::<web_sys::Element>() {
                        listen_box(x.clone());
                    }
                },
                if drag_over() {
                    div { class: "drop-hint pointer-events-none absolute inset-0 z-10 grid place-items-center rounded-xl text-blue text-[12.5px] font-semibold",
                        "Drop to attach: images go to the tray, files become chips"
                    }
                }
                // The chat's name and mark at the left of the box's top edge, always; the agent at
                // work at its right end, while it is busy.
                if let (Some(l), Some((k, _))) = (log, agent.clone()) {
                    // One row on the top edge: the name gives way to the working mark but keeps a few
                    // letters however narrow the box (the 360 px window with the sidebar open).
                    span { class: "box-edge pointer-events-none absolute -top-3 left-3 right-3 h-6 flex items-center justify-between gap-2 z-10",
                        super::working_mark::ChatLine { log: l }
                        super::working_mark::WorkingMark { log: l, pane: pane.clone(), kind: k }
                    }
                }
                // Esc's first press on the working chat: on the box's top edge, in the middle (the
                // chat's name at the left, the working mark at the right), for about a second.
                if esc_again {
                    div { class: "esc-again pointer-events-none absolute -top-3 left-1/2 -translate-x-1/2 max-w-[calc(100%-24px)] h-6 inline-flex items-center gap-1.5 px-2 rounded-full border border-yellow/60 bg-panel text-yellow text-[11.5px] whitespace-nowrap z-10 shadow-[0_2px_8px_rgba(0,0,0,.35)]",
                        role: "status",
                        span { class: "kbd", "Esc" }
                        span { class: "truncate", "again to stop all" }
                    }
                }
                // The menu for `/` or `@`, above the box.
                if menu_open {
                    div { class: "composer-menu absolute bottom-[calc(100%+6px)] left-0 w-[min(520px,100%)] max-h-[300px] overflow-y-auto rounded-[10px] border border-line2 bg-panel p-1.5 z-20 shadow-xl",
                        match menu.clone() {
                            Menu::Slash(items) => rsx! {
                                for (i, (name, desc, ours)) in items.into_iter().enumerate() {
                                    div { key: "{name}", class: if picked() == i { "menu-item flex gap-2 px-2.5 py-1.5 rounded-[7px] bg-raised cursor-pointer" } else { "menu-item flex gap-2 px-2.5 py-1.5 rounded-[7px] hover:bg-raised cursor-pointer" },
                                        onclick: move |_| choose(i),
                                        span { class: "font-mono text-[12.5px] text-fg-strong", "/{name}" }
                                        span { class: "text-faint text-[12px] truncate", "{desc}" }
                                        if ours { span { class: "ml-auto text-ghost text-[11px]", "chat" } }
                                    }
                                }
                            },
                            Menu::Paths { dir, items, note } => rsx! {
                                div { class: "path-menu-head flex items-center gap-2 px-2.5 pt-0.5 pb-1 text-faint text-[11px]",
                                    span { class: "font-mono text-fg-dim truncate", "{shown_dir(&dir)}" }
                                    span { class: "ml-auto whitespace-nowrap", span { class: "kbd", "Tab" } " completes · " span { class: "kbd", "↑↓" } " · " span { class: "kbd", "Esc" } }
                                }
                                if let Some(n) = note {
                                    div { class: "path-note px-2.5 py-1 text-faint text-[12px]", "{n}" }
                                } else if items.is_empty() {
                                    div { class: "path-note px-2.5 py-1 text-faint text-[12px]", "Nothing here matches" }
                                }
                                for (i, e) in items.into_iter().enumerate() {
                                    div { key: "{e.name}", class: if picked() == i { "menu-item path-item flex items-center gap-2 px-2.5 py-1 rounded-[7px] bg-raised cursor-pointer font-mono text-[12px] text-fg-strong" } else { "menu-item path-item flex items-center gap-2 px-2.5 py-1 rounded-[7px] hover:bg-raised cursor-pointer font-mono text-[12px] text-fg" },
                                        "data-name": "{e.name}",
                                        "data-dir": if e.dir { "yes" } else { "no" },
                                        // Keep the box's focus (and its caret) through the click.
                                        onmousedown: move |ev| ev.prevent_default(),
                                        onclick: move |_| choose(i),
                                        span { class: if e.dir { "text-blue flex" } else { "text-muted flex" }, super::Glyph { name: glyph_of(e.dir) } }
                                        span { class: "truncate", if e.dir { "{e.name}/" } else { "{e.name}" } }
                                        if !e.dir { span { class: "ml-auto text-faint text-[11px] whitespace-nowrap", "{at::human_size(e.size)}" } }
                                    }
                                }
                            },
                            Menu::None => rsx! {},
                        }
                    }
                }
                // A rewind being made: what sending does, and Cancel.
                if let Some(rsid) = rewinding.clone() {
                    div { class: "rewind-bar flex items-center gap-2 mb-2 min-h-8 py-1 pl-2.5 pr-1 rounded-[9px] border border-blue/40 bg-blue/10 text-[12px] text-fg-dim",
                        svg { class: "shrink-0 text-blue", width: "14", height: "14", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                            path { d: "M3.5 6.5h6.25a3.25 3.25 0 0 1 0 6.5H7" }
                            path { d: "M6 4 3.5 6.5 6 9" }
                        }
                        span { class: "font-semibold text-fg shrink-0", "Rewinding to this message" }
                        span { class: "min-w-0 truncate", "Send it as it is or changed. What came after is kept as an earlier branch." }
                        button { class: "rewind-cancel ml-auto shrink-0 h-6 px-2.5 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                            onclick: move |_| on_intent.call(ChatIntent::RewindCancel { session_id: rsid.clone() }),
                            "Cancel"
                        }
                    }
                }
                // Queued messages and live in-flight steer controls.
                if untold > 0 || inflight_steers > 0 || (running && queue_note.is_some()) {
                    div { class: "flex flex-wrap items-center gap-2 mb-2",
                        for (i, q) in queue.iter().enumerate().filter(|(i, _)| !queue_mid.get(*i).copied().unwrap_or(false)) {
                            {
                                let (s1, s2, s3) = (session.clone(), session.clone(), session.clone());
                                let q2 = q.clone();
                                let from = queue_mail.get(i).cloned().flatten();
                                rsx! {
                                    if let Some(from) = from {
                                        span { key: "q{i}", class: "queue-chip inline-flex items-center gap-1.5 h-6 px-2.5 rounded-xl bg-cyan/5 border border-dashed border-cyan/60 text-cyan text-[12px] max-w-[460px]",
                                            "data-told": "no", "data-mail": "{from}",
                                            title: "Mail: it goes in when the turn ends, or now with Tell it now",
                                            super::mail::Envelope { size: 12 }
                                            span { class: "truncate", "mail · {from}" }
                                        }
                                    } else {
                                        span { key: "q{i}", class: "queue-chip inline-flex items-center gap-1.5 h-6 pl-2 pr-1 rounded-xl bg-card border border-dashed border-ghost text-fg-dim text-[12px] max-w-[460px]",
                                            "data-told": "no",
                                            span { class: "text-faint", "⏵ queued ·" }
                                            span { class: "truncate", "{q}" }
                                            button { class: "chip-edit text-faint hover:text-fg px-1 cursor-pointer", title: "edit",
                                                onclick: move |_| { text.set(q2.clone()); if let Some(s) = s1.clone() { on_intent.call(ChatIntent::Unqueue { session_id: s, index: i }); } },
                                                "✎" }
                                            button { class: "chip-send text-faint hover:text-blue px-1 cursor-pointer", title: "Stop & send now: stops the running turn, then sends this",
                                                onclick: move |_| if let Some(s) = s2.clone() { on_intent.call(ChatIntent::SendNow { session_id: s, index: i }) },
                                                "⏵" }
                                            button { class: "chip-drop text-faint hover:text-red px-1 cursor-pointer", title: "drop",
                                                onclick: move |_| if let Some(s) = s3.clone() { on_intent.call(ChatIntent::Unqueue { session_id: s, index: i }) },
                                                "✕" }
                                        }
                                    }
                                }
                            }
                        }
                        // Tell it now: what is queued goes to the supervisor as new
                        // information at its next step; running sub-agents go on.
                        if running && untold > 0 {
                            if steering {
                                button { class: "tell-now inline-flex items-center gap-1.5 h-6 px-2.5 rounded-xl bg-blue text-bg font-semibold text-[12px] cursor-pointer",
                                    title: "Tell the supervisor now, as new information at its next step; running sub-agents go on",
                                    onclick: {
                                        let s = session.clone();
                                        move |_| if let Some(s) = s.clone() { on_intent.call(ChatIntent::TellNow { session_id: s }) }
                                    },
                                    "Tell it now"
                                    span { class: "kbd kbd-on-blue", "Enter" }
                                }
                            } else {
                                span { class: "tell-now-why text-faint text-[11.5px]",
                                    {format!("{} can't take new information during a turn.", agent.as_ref().map(|a| a.1.clone()).unwrap_or_else(|| "This agent".into()))}
                                }
                            }
                        }
                        if let Some(n) = queue_note.clone().filter(|_| untold > 0 || running) {
                            span { class: "queue-note text-yellow text-[11.5px]", "{n}" }
                        }
                        if inflight_steers > 0 || (running && untold > 0 && (!steering || queue_note.is_some())) {
                            button { class: "stop-and-send inline-flex items-center gap-1.5 h-6 px-2.5 rounded-xl border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                                title: if inflight_steers > 0 {
                                    "Stops the running turn immediately and sends your waiting message as a fresh turn"
                                } else {
                                    "Stops the running turn, then sends the first queued message"
                                },
                                onclick: {
                                    let s = session.clone();
                                    let has_inflight = inflight_steers > 0;
                                    let first = queue_mid.iter().position(|m| !m).unwrap_or(0);
                                    move |_| if let Some(s) = s.clone() {
                                        if has_inflight {
                                            on_intent.call(ChatIntent::InterruptAndSend { session_id: s });
                                        } else {
                                            on_intent.call(ChatIntent::SendNow { session_id: s, index: first });
                                        }
                                    }
                                },
                                "Stop & send now"
                            }
                        }
                    }
                }
                // The tray: directly above the text.
                super::attachments::Tray {
                    images: images.get(),
                    files: files.get(),
                    no_images: no_images.clone(),
                    on_remove_image: move |n: u32| {
                        fields.edit(|d| {
                            d.text = at::remove_token(&d.text, n);
                            d.images.retain(|i| i.n != n);
                        });
                    },
                    on_remove_file: move |i: usize| {
                        files.update(|f| {
                            if i < f.len() {
                                f.remove(i);
                            }
                        });
                    },
                    agent: agent.clone(),
                    caps: caps.clone(),
                    folder_name: super::widgets::folder_name(&folder),
                    on_way: move |(i, way): (usize, at::FileWay)| {
                        files.update(|v| {
                            if let Some(f) = v.get_mut(i) {
                                f.way = way;
                            }
                        });
                    },
                    on_copy: {
                        let call = try_consume_context::<super::widgets::GitCall>();
                        let folder = folder.clone();
                        move |(i, to): (usize, String)| {
                            let Some(f) = files.peek().get(i).cloned() else { return };
                            let Some(call) = call.clone() else { return };
                            let folder = folder.clone();
                            spawn(async move {
                                let r = super::widgets::ask::<wire::Copied>(&call, wire::GitRequest::CopyIn { folder, upload: f.upload.clone(), path: if f.upload.is_some() { None } else { f.abs.clone() }, to }).await;
                                let at_i = files.peek().iter().position(|x| *x == f);
                                let Some(i) = at_i else { return };
                                match r {
                                    Ok(c) if c.rel.is_some() => {
                                        // Copied: the chip becomes an `@` reference to it in the folder.
                                        let rel = c.rel.unwrap_or_default();
                                        files.update(|v| {
                                            v.remove(i);
                                        });
                                        let (t, pos) = at::insert_at(&text.peek(), *cursor.peek(), &format!("@{rel}"));
                                        let mut r = refs.peek();
                                        if !r.contains(&rel) {
                                            r.push(rel);
                                        }
                                        refs.set(r);
                                        let mut c = caret;
                                        c.set(Some(pos));
                                        cursor.set(pos);
                                        text.set(t);
                                    }
                                    Ok(c) => {
                                        files.update(|v| {
                                            if let Some(x) = v.get_mut(i) {
                                                x.copy_note = Some("that name is taken in the folder; nothing was overwritten: pick another".into());
                                                x.copy_to = c.suggestion;
                                            }
                                        });
                                    }
                                    Err(e) => {
                                        files.update(|v| {
                                            if let Some(x) = v.get_mut(i) {
                                                x.copy_note = Some(e);
                                            }
                                        });
                                    }
                                }
                            });
                        }
                    },
                }
                if let Some(why) = held.clone().filter(|_| no_images.is_none()) {
                    div { class: "attach-held mb-2 text-red text-[11.5px]", "{why}" }
                }
                if let Some(n) = att_note() {
                    div { class: "attach-note mb-2 flex items-center gap-2 text-yellow text-[11.5px]",
                        span { class: "min-w-0", "{n}" }
                        button { class: "text-muted hover:text-fg cursor-pointer", title: "Dismiss", onclick: move |_| att_note.set(None), "×" }
                    }
                }
                input { r#type: "file", multiple: true, class: "attach-input hidden", tabindex: "-1",
                    onmounted: {
                        let picker = picker.clone();
                        move |e: MountedEvent| {
                            if let Some(x) = e.data().downcast::<web_sys::Element>() {
                                *picker.borrow_mut() = x.clone().dyn_into::<web_sys::HtmlInputElement>().ok();
                                listen_picker(x.clone());
                            }
                        }
                    },
                }
                // The chat's icon (variant A): in the box's own upper-left corner, 36 px, on
                // the box's padding. The text is the box's plain text field, so only its first line can
                // be pushed in: it sits beside the icon on the icon's baseline, and every later line runs
                // under it at the box's full width. With no icon, the box is as it always was.
                div { class: "composer-text relative",
                // On by default (the agent's icon until one is chosen); the icon itself opens
                // the picker, as ⋯ → Icon… does.
                if has_icon {
                    {
                        let (kind_attr, value) = match (&icon, agent_kind) {
                            (Some(wire::icon::Icon::Emoji(e)), _) => ("emoji", e.clone()),
                            (Some(wire::icon::Icon::Picture(f)), _) => ("picture", f.clone()),
                            (None, Some(k)) => ("agent", k.key().to_owned()),
                            (None, None) => ("agent", String::new()),
                        };
                        let pick = {
                            let chat = icon_chat.clone();
                            let pane = pane.clone();
                            move || {
                                if let Some(sid) = chat.clone() {
                                    on_intent.call(ChatIntent::PickIcon { session_id: sid, pane: Some(pane.clone()).filter(|p| !p.is_empty()) });
                                }
                            }
                        };
                        let pick2 = pick.clone();
                        rsx! {
                            button { r#type: "button", class: "composer-icon absolute -left-1 -top-1 z-[1] block p-0 rounded-[8px] cursor-pointer outline-none focus-visible:ring-2 focus-visible:ring-blue hover:brightness-110",
                                title: "Change icon", "aria-label": "Change icon",
                                "data-kind": "{kind_attr}", "data-icon": "{value}",
                                onclick: move |e| { e.stop_propagation(); pick(); },
                                oncontextmenu: move |e| { e.prevent_default(); e.stop_propagation(); pick2(); },
                                if let Some(ic) = icon.clone() {
                                    super::icon_picker::ChatIcon { icon: ic, size: 36 }
                                } else if let Some(k) = agent_kind {
                                    span { class: "chat-icon-tile grid place-items-center rounded-[8px] border border-line2 bg-card select-none",
                                        style: "width:36px;height:36px",
                                        super::AgentIcon { kind: k, size: 22 }
                                    }
                                }
                            }
                        }
                    }
                }
                textarea {
                    // With an icon: the first line pushed in past it, on its baseline (`composer-has-icon`).
                    class: if has_icon { "composer-has-icon w-full min-h-8 max-h-[40vh] overflow-y-auto resize-none bg-transparent outline-none text-fg-strong text-[13.5px] leading-[21px] placeholder:text-faint indent-[42px] pt-[11px]" } else { "w-full min-h-6 max-h-[40vh] overflow-y-auto resize-none bg-transparent outline-none text-fg-strong text-[13.5px] leading-[21px] placeholder:text-faint" },
                    "data-composer-input": "yes",
                    rows: "1",
                    disabled: !enabled,
                    placeholder: if listening { "Listening…".to_owned() } else if let Some(p) = &placeholder { p.clone() } else if enabled { "Message the agent".to_owned() } else { "Start a session to write here".to_owned() },
                    // Safe-Share: the box shows what is typed in it while it has the focus (question 3); a draft
                    // shared from another window or pane is drawn masked while it does not.
                    value: if crate::safeshare::on() && !box_focused() { crate::safeshare::m(&text.get()) } else { text.get() },
                    onmounted: {
                        let area = area.clone();
                        move |e: MountedEvent| {
                            if let Some(x) = e.data().downcast::<web_sys::Element>() {
                                *area.borrow_mut() = x.clone().dyn_into::<web_sys::HtmlTextAreaElement>().ok();
                                if debug_keys() {
                                    log_key_events(x, on_intent);
                                }
                            }
                        }
                    },
                    onresize: move |e| {
                        let new_w = e.get_border_box_size().map(|s| s.width.round() as i32).unwrap_or(0);
                        let st = *resize_state.peek();
                        if new_w > 0 && st.measured && (new_w - st.last_width_px).abs() >= 4 {
                            let mut next = st;
                            next.measured = false;
                            resize_state.set(next);
                            let cur = *resize_epoch.peek();
                            resize_epoch.set(cur.wrapping_add(1));
                        }
                    },
                    oninput: {
                        let box_hold_seq_in = box_hold_seq.clone();
                        let area_hold = area.clone();
                        let live_enabled_hold = live_enabled.clone();
                        let live_dictation_hold = live_dictation.clone();
                        let live_instant_hold = live_instant_space.clone();
                        move |e| {
                        let v = e.value();
                        let now = js_sys::Date::now();
                        let cur = text.peek();
                        // Hold to talk, from what lands in the box (as Claude Code does): a space,
                        // then the key's repeat spaces arriving fast, is a hold, whatever the key
                        // events said (an input method may send them as "Process" or not at all).
                        // Gate all Space-hold triggers reactively on "Hold Space to talk" (`live_instant_hold`),
                        // while still allowing an already-listening hold to absorb repeat spaces cleanly.
                        if let Some(at) = one_space_inserted(&cur, &v).filter(|_| dictation_on) {
                            let r = run.peek().clone();
                            let hold_space_enabled = live_instant_hold.get();
                            if !hold_space_enabled && !r.as_ref().is_some_and(|x| x.phase == Phase::Listening) {
                                let next = box_hold_seq_in.get().wrapping_add(1);
                                box_hold_seq_in.set(next);
                                run.set(None);
                            } else if fast_start {
                                match r {
                                    Some(mut r) if r.phase == Phase::Listening => {
                                        // Repeat spaces while listening: taken back out, and they keep the hold alive.
                                        r.last = now;
                                        r.downs += 1;
                                        run.set(Some(r));
                                        if let Some(a) = area_in.borrow().as_ref() {
                                            a.set_value(&cur);
                                            let units = cur[..at.min(cur.len())].encode_utf16().count() as u32;
                                            let _ = a.set_selection_range(units, units);
                                        }
                                        return;
                                    }
                                    Some(mut r) if !r.doc && r.trigger == TriggerKind::BoxHold220 && at == r.pos + r.count => {
                                        r.count += 1;
                                        r.last = now;
                                        r.downs += 1;
                                        run.set(Some(r));
                                    }
                                    _ => {
                                        // Trigger C (`dictation-fast-start`): deterministic 220 ms hold-Space timer
                                        // inside `<textarea>` (independent of OS repeat delay); normal typing taps
                                        // cancel immediately on keyup/rollover with zero `getUserMedia`.
                                        let seq = box_hold_seq_in.get().wrapping_add(1);
                                        box_hold_seq_in.set(seq);
                                        run.set(Some(Run {
                                            orig: cur.clone(),
                                            pos: at,
                                            end: at,
                                            count: 1,
                                            last: now,
                                            started_at: now,
                                            phase: Phase::Tap,
                                            doc: false,
                                            ups: false,
                                            downs: 1,
                                            trigger: TriggerKind::BoxHold220,
                                            deferred_space_replace: false,
                                        }));
                                        let seq_ref = box_hold_seq_in.clone();
                                        let area_t = area_hold.clone();
                                        let enabled_t = live_enabled_hold.clone();
                                        let dict_t = live_dictation_hold.clone();
                                        let instant_t = live_instant_hold.clone();
                                        spawn(async move {
                                            crate::clock::sleep_ms(FAST_HOLD_BOX_MS).await;
                                            if seq_ref.get() != seq {
                                                return;
                                            }
                                            let r = run.peek().clone();
                                            let Some(mut r) = r else { return };
                                            if r.doc
                                                || r.phase == Phase::Listening
                                                || !enabled_t.get()
                                                || !dict_t.get()
                                                || !instant_t.get()
                                                || *hold_talking.peek()
                                            {
                                                return;
                                            }
                                            if let Some(a) = area_t.borrow().as_ref() {
                                                a.set_value(&r.orig);
                                                let u_s = r.orig[..r.pos.min(r.orig.len())].encode_utf16().count() as u32;
                                                let u_e = r.orig[..r.end.min(r.orig.len())].encode_utf16().count() as u32;
                                                let _ = a.set_selection_range(u_s, u_e);
                                            }
                                            let anc = crate::dictation_queue::DictationAnchor::range(r.orig.clone(), r.pos, r.end);
                                            text.set(r.orig.clone());
                                            anchor.set(Some(anc.clone()));
                                            if crate::dictation_queue::dictation_queue_flag() {
                                                base_set(Some((anc, 0)));
                                            }
                                            r.phase = Phase::Listening;
                                            r.started_at = js_sys::Date::now();
                                            run.set(Some(r));
                                            hold_talking.set(true);
                                            on_intent.call(ChatIntent::StartDictation);
                                        });
                                    }
                                }
                            } else {
                            match r {
                                Some(mut r) if r.phase == Phase::Listening => {
                                    // Repeat spaces while listening: taken back out, and they keep the hold alive.
                                    r.last = now;
                                    r.downs += 1;
                                    run.set(Some(r));
                                    if let Some(a) = area_in.borrow().as_ref() {
                                        a.set_value(&cur);
                                        let units = cur[..at.min(cur.len())].encode_utf16().count() as u32;
                                        let _ = a.set_selection_range(units, units);
                                    }
                                    return;
                                }
                                Some(mut r) if at == r.pos + r.count && now - r.last <= FIRST_REPEAT_MS => {
                                    let gap = now - r.last;
                                    r.count += 1;
                                    r.last = now;
                                    r.downs += 1;
                                    if r.count >= 3 && gap <= REPEAT_MS && enabled && !listening {
                                        // A hold: the warmup spaces go, listening starts where the first one went.
                                        if let Some(a) = area_in.borrow().as_ref() {
                                            a.set_value(&r.orig);
                                        }
                                        let anc = crate::dictation_queue::DictationAnchor::range(r.orig.clone(), r.pos, r.end);
                                        text.set(r.orig.clone());
                                        anchor.set(Some(anc.clone()));
                                        if crate::dictation_queue::dictation_queue_flag() {
                                            base_set(Some((anc, 0)));
                                        }
                                        r.phase = Phase::Listening;
                                        run.set(Some(r));
                                        hold_talking.set(true);
                                        on_intent.call(ChatIntent::StartDictation);
                                        // Release: keyup, or the repeat stream stopping for 150 ms.
                                        spawn(async move {
                                            loop {
                                                crate::clock::sleep_ms(50).await;
                                                let r = run.peek().clone();
                                                match r {
                                                    Some(r) if r.phase == Phase::Listening => {
                                                        if !r.ups && js_sys::Date::now() - r.last > RELEASE_MS {
                                                            run.set(None);
                                                            if *hold_talking.peek() {
                                                                hold_talking.set(false);
                                                                on_intent.call(ChatIntent::StopDictation { discard: false });
                                                            }
                                                            break;
                                                        }
                                                    }
                                                    _ => break,
                                                }
                                            }
                                        });
                                        return;
                                    }
                                    // The first repeat: "keep holding…".
                                    if r.count == 2 {
                                        r.phase = Phase::Warm;
                                        let stamp = r.last;
                                        spawn(async move {
                                            crate::clock::sleep_ms(FIRST_REPEAT_MS as i32 + 50).await;
                                            let r = run.peek().clone();
                                            if let Some(r) = r {
                                                if r.phase == Phase::Warm && r.last == stamp {
                                                    run.set(None);
                                                }
                                            }
                                        });
                                    }
                                    run.set(Some(r));
                                }
                                _ => run.set(Some(Run { orig: cur.clone(), pos: at, end: at, count: 1, last: now, started_at: now, phase: Phase::Tap, doc: false, ups: false, downs: 1, trigger: TriggerKind::Legacy, deferred_space_replace: false })),
                            }
                            }
                        } else if run.peek().as_ref().is_some_and(|r| r.phase != Phase::Listening) {
                            box_hold_seq_in.set(box_hold_seq_in.get().wrapping_add(1));
                            run.set(None);
                        }
                        // Where the caret is now: `@` completes the word it is in.
                        let v_utf16_len = v.encode_utf16().count() as u32;
                        let units = area_in.borrow().as_ref().and_then(|a| a.selection_start().ok().flatten()).unwrap_or(v_utf16_len);
                        let sel_end = area_in.borrow().as_ref().and_then(|a| a.selection_end().ok().flatten()).unwrap_or(units);
                        let pos = byte_at(&v, units);
                        if at_closed.peek().is_some_and(|st| at::at_word(&v, pos).map(|w| w.0) != Some(st)) {
                            at_closed.set(None);
                        }
                        let bound_log = *bound_to.peek();
                        if let Some(l) = bound_log {
                            let mut dc = l.dictation_caret;
                            let has_dc = dc.peek().is_some();
                            if has_dc {
                                dc.set(None);
                            }
                        }
                        if sel_restore.peek().is_some() {
                            let mut sr = sel_restore;
                            sr.set(None);
                        }
                        if caret.peek().is_some() {
                            let mut c = caret;
                            c.set(None);
                        }
                        last_user_sel.set(Some((units, sel_end, v_utf16_len)));
                        cursor.set(pos);
                        picked.set(0);
                        text.set(v);
                        }
                    },
                    onclick: move |_| {
                        let t = text.peek();
                        if let Some(a) = area_click.borrow().as_ref() {
                            if let Some(u) = a.selection_start().ok().flatten() {
                                let e = a.selection_end().ok().flatten().unwrap_or(u);
                                last_user_sel.set(Some((u, e, t.encode_utf16().count() as u32)));
                                cursor.set(byte_at(&t, u));
                            }
                        }
                    },
                    onselect: {
                        let area_sel = area.clone();
                        move |_| {
                            let t = text.peek();
                            if let Some(a) = area_sel.borrow().as_ref() {
                                if let Some(u) = a.selection_start().ok().flatten() {
                                    let e = a.selection_end().ok().flatten().unwrap_or(u);
                                    last_user_sel.set(Some((u, e, t.encode_utf16().count() as u32)));
                                    cursor.set(byte_at(&t, u));
                                }
                            }
                        }
                    },
                    onkeyup: {
                        let box_hold_seq_up = box_hold_seq.clone();
                        move |e| {
                        // Arrows and Home/End/Page move the caret; `@` and `last_user_sel` follow it.
                        if matches!(
                            e.key(),
                            Key::ArrowLeft
                                | Key::ArrowRight
                                | Key::ArrowUp
                                | Key::ArrowDown
                                | Key::Home
                                | Key::End
                                | Key::PageUp
                                | Key::PageDown
                        ) {
                            let t = text.peek();
                            if let Some(a) = area_caret.borrow().as_ref() {
                                if let Some(u) = a.selection_start().ok().flatten() {
                                    let end_u = a.selection_end().ok().flatten().unwrap_or(u);
                                    last_user_sel.set(Some((u, end_u, t.encode_utf16().count() as u32)));
                                    cursor.set(byte_at(&t, u));
                                }
                            }
                        }
                        if e.key() == Key::Character(" ".into()) || e.code() == Code::Space {
                            let r = run.peek().clone();
                            // If bare Space was intercepted over a highlighted selection and released
                            // before hold-to-talk engaged, apply the deferred single-space replacement
                            // cleanly so short Space taps still replace highlighted text like normal.
                            if let Some(r0) = r.as_ref().filter(|r| !r.doc && r.deferred_space_replace && r.phase != Phase::Listening) {
                                box_hold_seq_up.set(box_hold_seq_up.get().wrapping_add(1));
                                let start = crate::dictation_queue::clamp_char_boundary(&r0.orig, r0.pos);
                                let end = crate::dictation_queue::clamp_char_boundary(&r0.orig, r0.end).max(start);
                                let replaced = format!("{} {}", &r0.orig[..start], &r0.orig[end..]);
                                let new_caret = start + 1;
                                run.set(None);
                                if let Some(a) = area_caret.borrow().as_ref() {
                                    a.set_value(&replaced);
                                    let u = replaced[..new_caret].encode_utf16().count() as u32;
                                    let _ = a.set_selection_range(u, u);
                                    last_user_sel.set(Some((u, u, replaced.encode_utf16().count() as u32)));
                                }
                                cursor.set(new_caret);
                                text.set(replaced);
                                return;
                            }
                            if fast_start {
                                if let Some(r0) = r.as_ref().filter(|r| !r.doc) {
                                    if r0.phase != Phase::Listening && js_sys::Date::now() - r0.started_at < 180.0 {
                                        // Fast typing tap (< 180 ms): cancel 220 ms hold timer immediately.
                                        box_hold_seq_up.set(box_hold_seq_up.get().wrapping_add(1));
                                        run.set(None);
                                        return;
                                    }
                                }
                            }
                            let seen = r.as_ref().map(|r| r.downs);
                            if let Some(mut r) = r.filter(|r| !r.ups) {
                                r.ups = true;
                                run.set(Some(r));
                            }
                            let debounce_ms = if fast_start { FAST_RELEASE_DEBOUNCE_MS } else { RELEASE_DEBOUNCE_MS };
                            let seq_up = box_hold_seq_up.clone();
                            spawn(async move {
                                crate::clock::sleep_ms(debounce_ms).await;
                                let r = run.peek().clone();
                                if let Some(r) = r {
                                    if !r.doc && Some(r.downs) == seen {
                                        if r.phase != Phase::Tap {
                                            seq_up.set(seq_up.get().wrapping_add(1));
                                            run.set(None);
                                            if *hold_talking.peek() {
                                                hold_talking.set(false);
                                                on_intent.call(ChatIntent::StopDictation { discard: false });
                                            }
                                        } else if fast_start {
                                            seq_up.set(seq_up.get().wrapping_add(1));
                                            run.set(None);
                                        }
                                    }
                                }
                            });
                        }
                        }
                    },
                    // Safe-Share's focus mark is kept only in a window that is on: off, it touches nothing here.
                    onfocus: move |_| { focused_once.set(true); if crate::safeshare::on() { box_focused.set(true); } },
                    onblur: {
                        let box_hold_seq_blur = box_hold_seq.clone();
                        move |_| {
                        if *box_focused.peek() { box_focused.set(false); }
                        // Focus left mid-hold: finish as if Space came up.
                        box_hold_seq_blur.set(box_hold_seq_blur.get().wrapping_add(1));
                        run.set(None);
                        if *hold_talking.peek() {
                            hold_talking.set(false);
                            on_intent.call(ChatIntent::StopDictation { discard: false });
                        }
                        }
                    },
                    onkeydown: {
                        let box_hold_seq_kd = box_hold_seq.clone();
                        let area_kd = area.clone();
                        let live_enabled_kd = live_enabled.clone();
                        let live_dictation_kd = live_dictation.clone();
                        let live_instant_kd = live_instant_space.clone();
                        let restore_selection_kd = restore_selection_text.clone();
                        move |e| {
                        let k = e.key();
                        // While a hold is listening, the key's repeats type nothing (the ones an input
                        // method commits anyway are taken out in oninput) and keep the hold alive.
                        let space_key = k == Key::Character(" ".into()) || e.code() == Code::Space;
                        if space_key && *hold_talking.peek() {
                            e.prevent_default();
                            let r = run.peek().clone();
                            if let Some(mut r) = r {
                                r.last = js_sys::Date::now();
                                r.downs += 1;
                                run.set(Some(r));
                            }
                            return;
                        }
                        // Hold Space over highlighted text: prevent bare Space from clobbering the
                        // highlighted selection before hold-to-talk starts. If released early (< 220 ms
                        // or before repeat threshold), `onkeyup` applies the normal single-space replace.
                        let bare_space = space_key
                            && !e.is_composing()
                            && !e.modifiers().ctrl()
                            && !e.modifiers().alt()
                            && !e.modifiers().meta()
                            && !e.modifiers().shift()
                            && enabled
                            && dictation_on
                            && live_instant_kd.get();
                        if bare_space {
                            let existing = run.peek().clone();
                            let existing_is_none = existing.is_none();
                            if let Some(mut r) = existing.filter(|r| !r.doc && r.deferred_space_replace && r.phase != Phase::Listening) {
                                e.prevent_default();
                                let now = js_sys::Date::now();
                                let gap = now - r.last;
                                r.count += 1;
                                r.last = now;
                                r.downs += 1;
                                if !fast_start && r.count >= 3 && gap <= REPEAT_MS && enabled && !listening {
                                    let anc = crate::dictation_queue::DictationAnchor::range(r.orig.clone(), r.pos, r.end);
                                    anchor.set(Some(anc.clone()));
                                    if crate::dictation_queue::dictation_queue_flag() {
                                        base_set(Some((anc, 0)));
                                    }
                                    r.phase = Phase::Listening;
                                    r.started_at = now;
                                    run.set(Some(r));
                                    hold_talking.set(true);
                                    on_intent.call(ChatIntent::StartDictation);
                                    spawn(async move {
                                        loop {
                                            crate::clock::sleep_ms(50).await;
                                            let r = run.peek().clone();
                                            match r {
                                                Some(r) if r.phase == Phase::Listening => {
                                                    if !r.ups && js_sys::Date::now() - r.last > RELEASE_MS {
                                                        run.set(None);
                                                        if *hold_talking.peek() {
                                                            hold_talking.set(false);
                                                            on_intent.call(ChatIntent::StopDictation { discard: false });
                                                        }
                                                        break;
                                                    }
                                                }
                                                _ => break,
                                            }
                                        }
                                    });
                                } else {
                                    if !fast_start && r.count == 2 {
                                        r.phase = Phase::Warm;
                                    }
                                    run.set(Some(r));
                                }
                                return;
                            } else if existing_is_none {
                                let cur = text.peek();
                                let anc = capture_selection(&area_kd, &cur, true);
                                if anc.has_selection() {
                                    e.prevent_default();
                                    let now = js_sys::Date::now();
                                    let seq = box_hold_seq_kd.get().wrapping_add(1);
                                    box_hold_seq_kd.set(seq);
                                    run.set(Some(Run {
                                        orig: anc.orig,
                                        pos: anc.start,
                                        end: anc.end,
                                        count: 1,
                                        last: now,
                                        started_at: now,
                                        phase: Phase::Tap,
                                        doc: false,
                                        ups: false,
                                        downs: 1,
                                        trigger: if fast_start { TriggerKind::BoxHold220 } else { TriggerKind::Legacy },
                                        deferred_space_replace: true,
                                    }));
                                    if fast_start {
                                        let seq_ref = box_hold_seq_kd.clone();
                                        let enabled_t = live_enabled_kd.clone();
                                        let dict_t = live_dictation_kd.clone();
                                        let instant_t = live_instant_kd.clone();
                                        spawn(async move {
                                            crate::clock::sleep_ms(FAST_HOLD_BOX_MS).await;
                                            if seq_ref.get() != seq {
                                                return;
                                            }
                                            let r = run.peek().clone();
                                            let Some(mut r) = r else { return };
                                            if r.doc
                                                || r.phase == Phase::Listening
                                                || !enabled_t.get()
                                                || !dict_t.get()
                                                || !instant_t.get()
                                                || *hold_talking.peek()
                                            {
                                                return;
                                            }
                                            let anc = crate::dictation_queue::DictationAnchor::range(r.orig.clone(), r.pos, r.end);
                                            anchor.set(Some(anc.clone()));
                                            if crate::dictation_queue::dictation_queue_flag() {
                                                base_set(Some((anc, 0)));
                                            }
                                            r.phase = Phase::Listening;
                                            r.started_at = js_sys::Date::now();
                                            run.set(Some(r));
                                            hold_talking.set(true);
                                            on_intent.call(ChatIntent::StartDictation);
                                        });
                                    }
                                    return;
                                }
                            }
                        }
                        if !space_key
                            && run
                                .peek()
                                .as_ref()
                                .is_some_and(|r| !r.doc && r.phase != Phase::Listening && (fast_start || r.deferred_space_replace))
                        {
                            // Key rollover onto another key cancels hold-Space warmup immediately.
                            // If a bare Space over a highlighted selection was deferred and the next
                            // key is a printable character (or Enter/Tab), apply that Space first so
                            // fast typing (`Space` then `a`) does not drop the Space.
                            let cancelled = run.peek().clone();
                            box_hold_seq_kd.set(box_hold_seq_kd.get().wrapping_add(1));
                            run.set(None);
                            let apply_space = matches!(k, Key::Character(_) | Key::Enter | Key::Tab)
                                && !e.modifiers().ctrl()
                                && !e.modifiers().alt()
                                && !e.modifiers().meta();
                            if apply_space {
                                if let Some(r0) = cancelled.filter(|r| r.deferred_space_replace) {
                                    let start = crate::dictation_queue::clamp_char_boundary(&r0.orig, r0.pos);
                                    let end = crate::dictation_queue::clamp_char_boundary(&r0.orig, r0.end).max(start);
                                    let replaced = format!("{} {}", &r0.orig[..start], &r0.orig[end..]);
                                    let new_caret = start + 1;
                                    if let Some(a) = area_kd.borrow().as_ref() {
                                        a.set_value(&replaced);
                                        let u = replaced[..new_caret].encode_utf16().count() as u32;
                                        let _ = a.set_selection_range(u, u);
                                        last_user_sel.set(Some((u, u, replaced.encode_utf16().count() as u32)));
                                    }
                                    cursor.set(new_caret);
                                    text.set(replaced);
                                }
                            }
                        }
                        if (listening || run.peek().is_some()) && k == Key::Escape && (listening || run.peek().as_ref().is_some_and(|r| r.phase != Phase::Tap)) {
                            box_hold_seq_kd.set(box_hold_seq_kd.get().wrapping_add(1));
                            run.set(None);
                            hold_talking.set(false);
                            e.prevent_default();
                            e.stop_propagation();
                            if let Some((anc, _)) = base_get() {
                                restore_selection_kd(anc);
                            }
                            base_set(None);
                            on_intent.call(ChatIntent::StopDictation { discard: true });
                            return;
                        }
                        if *pending_send.peek() && k == Key::Escape {
                            e.prevent_default();
                            e.stop_propagation();
                            pending_send.set(false);
                            pending_send_note.set(None);
                            return;
                        }
                        // The paperclip's key.
                        if e.modifiers().alt() && (k == Key::Character("u".into()) || e.code() == Code::KeyU) {
                            e.prevent_default();
                            e.stop_propagation();
                            key_picker();
                            return;
                        }
                        if menu_open {
                            match k {
                                Key::ArrowDown if menu_len > 0 => { e.prevent_default(); picked.set((picked() + 1) % menu_len); return; }
                                Key::ArrowUp if menu_len > 0 => { e.prevent_default(); picked.set((picked() + menu_len - 1) % menu_len); return; }
                                Key::Tab | Key::Enter if menu_len > 0 && !e.modifiers().shift() && !(e.modifiers().ctrl() && e.modifiers().alt()) => { e.prevent_default(); choose(picked()); return; }
                                Key::Escape => {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    if text.peek().starts_with('/') {
                                        text.set(String::new());
                                    } else if let Some((st, _)) = at::at_word(&text.peek(), *cursor.peek()) {
                                        at_closed.set(Some(st));
                                    }
                                    return;
                                }
                                _ => {}
                            }
                        }
                        // Up in an empty box brings back this chat's earlier prompts; Down goes newer,
                        // back to empty; Esc empties it. Once the text is edited, or in any box with
                        // text of its own, the arrows move the cursor as usual.
                        let plain = !e.modifiers().shift() && !e.modifiers().ctrl() && !e.modifiers().alt() && !e.modifiers().meta();
                        if plain && matches!(k, Key::ArrowUp | Key::ArrowDown | Key::Escape) {
                            if let (Some(log), Some(_)) = (log, session.clone()) {
                                let cur = text.peek();
                                let browsing = recall_get().filter(|(_, t)| *t == cur).map(|(n, _)| n);
                                let step = recall_step(&k, browsing, cur.trim().is_empty());
                                if let Some(n) = step {
                                    e.prevent_default();
                                    e.stop_propagation();
                                    let mut c = caret;
                                    match (n, log.prompt_back(n)) {
                                        (0, _) => {
                                            recall_set(None);
                                            text.set(String::new());
                                        }
                                        (_, Some(p)) => {
                                            recall_set(Some((n, p.clone())));
                                            c.set(Some(p.len()));
                                            text.set(p);
                                        }
                                        // Nothing older: stay on the oldest.
                                        (_, None) => {}
                                    }
                                    return;
                                }
                            }
                        }
                        // Shift Tab steps to the agent's next mode, as in Zed.
                        if k == Key::Tab && e.modifiers().shift() {
                            e.prevent_default();
                            if let Some(s) = cycle_session.clone() {
                                if let Some(next) = next_mode(&s, cycle_options.as_deref(), cycle_modes.as_ref()) {
                                    on_intent.call(next);
                                }
                            }
                            return;
                        }
                        if k == Key::Enter && !e.modifiers().shift() && !(e.modifiers().ctrl() && e.modifiers().alt()) {
                            e.prevent_default();
                            send(());
                        }
                        }
                    },
                }
                }
                if let Some(err) = dictation.error.clone().or_else(|| {
                    crate::dictation_queue::dictation_queue_flag()
                        .then(|| log.and_then(|l| l.dictation_error.read().clone()))
                        .flatten()
                }).or_else(|| pending_send_note()) {
                    {
                        let dismiss_sid = session.clone();
                        rsx! {
                            div {
                                class: "dictation-error flex items-start justify-between gap-2 mt-1.5 px-2.5 py-1.5 rounded-lg border border-red/35 bg-red/10 text-red text-[12px] leading-snug break-words",
                                role: "alert",
                                span { class: "min-w-0 flex-1", "Dictation: {err}" }
                                button {
                                    class: "dictation-error-dismiss shrink-0 size-5 grid place-items-center rounded text-red/80 hover:text-red hover:bg-red/15 cursor-pointer leading-none",
                                    title: "Dismiss",
                                    "aria-label": "Dismiss dictation error",
                                    onclick: move |_| {
                                        pending_send_note.set(None);
                                        on_intent.call(ChatIntent::DismissDictationError { session_id: dismiss_sid.clone() });
                                    },
                                    "×"
                                }
                            }
                        }
                    }
                }
                if let Some((cfg_err, dismiss_sid)) = log
                    .and_then(|l| l.config_error.read().clone())
                    .zip(session.clone())
                {
                    div {
                        class: "config-error flex items-start justify-between gap-2 mt-1.5 px-2.5 py-1.5 rounded-lg border border-red/35 bg-red/10 text-red text-[12px] leading-snug break-words",
                        role: "alert",
                        span { class: "min-w-0 flex-1", "{cfg_err}" }
                        button {
                            class: "config-error-dismiss shrink-0 size-5 grid place-items-center rounded text-red/80 hover:text-red hover:bg-red/15 cursor-pointer leading-none",
                            title: "Dismiss",
                            "aria-label": "Dismiss option error",
                            onclick: move |_| {
                                on_intent.call(ChatIntent::DismissConfigError { session_id: dismiss_sid.clone() });
                            },
                            "×"
                        }
                    }
                }
                // The bar wraps rather than overflow: the left group gives way first (the model in
                // the agent pill truncates, the hints drop out), then the right group moves down.
                div { class: "composer-bar flex flex-wrap items-center gap-x-2 gap-y-1.5 mt-1.5 min-w-0",
                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                    if let (Some(s), Some((kind, label))) = (session.clone(), agent.clone()) {
                        AgentPill { session: s, kind, label, options: options.clone(), on_intent }
                    }
                    if let Some(s) = session.clone() {
                        ModeControl { session: s, options: options.clone(), modes: modes.clone(), on_intent }
                    }
                    // Accept all in this chat (`accept-all-in-this-chat`): amber, by the mode, with Turn off.
                    if let Some(s) = session.clone().filter(|s| crate::perms::accepting_all(&s.0)) {
                        AcceptAllChip { session: s.0.to_string() }
                    }
                    // While listening the hints give way to the dictation's own (and to the microphone's late notice).
                    if !listening && !dictation.asking && !dictation.opened_late {
                        // With the accept-all chip showing, the hints give way before the agent's model name does.
                        span { class: if chip_on { "composer-hints hidden @[720px]:inline shrink-[999] text-faint text-[11.5px] whitespace-nowrap truncate min-w-0" } else { "composer-hints hidden @[720px]:inline text-faint text-[11.5px] whitespace-nowrap truncate min-w-0" },
                            span { class: "kbd", "/" } " commands · " span { class: "kbd", "@" } " a file · paste images · " span { class: "kbd", "Esc Esc" } " stop all"
                        }
                    }
                    if run().is_some_and(|r| r.phase == Phase::Warm) && !listening {
                        span { class: "keep-holding min-w-0 truncate text-yellow text-[11.5px]", "keep holding…" }
                    } else if dictation.needs_model && !dictation_chosen && !listening {
                        span { class: "dictation-choose min-w-0 truncate inline-flex items-center gap-1 text-yellow text-[11.5px] whitespace-nowrap",
                            "Dictation has no model yet:"
                            button { class: "dictation-choose-link text-blue underline underline-offset-2 cursor-pointer hover:text-fg",
                                onclick: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::Dictation), folder: None }),
                                "choose one in Settings › Dictation"
                            }
                        }
                    } else if dictation.opened_late && !listening {
                        // `mic-opened-too-late`: the hold ended before the browser opened the microphone.
                        span { class: "mic-opened-too-late min-w-0 truncate text-yellow text-[11.5px] whitespace-nowrap", title: "The microphone opened only after Space was released, so nothing was recorded", "The microphone opened too late, hold again" }
                    } else if fast_start && listening && (dictation.asking || !dictation.receiving_audio) {
                        // Honest 3-state cue (`dictation-fast-start`): calm amber `Opening mic…`
                        // until the first real audio frame arrives from the AudioWorklet.
                        span { class: "mic-opening min-w-0 truncate inline-flex items-center gap-1.5 text-yellow text-[11.5px] whitespace-nowrap",
                            "data-state": "opening",
                            span { class: "size-[7px] rounded-full bg-yellow" }
                            if dictation.slow_open {
                                "Allow the microphone in the browser's prompt to dictate"
                            } else {
                                "Opening mic…"
                            }
                        }
                    } else if !fast_start && dictation.asking {
                        span { class: "mic-asking min-w-0 truncate text-yellow text-[11.5px]",
                            "Allow the microphone in the browser's prompt to dictate"
                        }
                    } else if listening {
                        {
                            let release_hint = if fast_start {
                                match run().map(|r| r.trigger) {
                                    Some(TriggerKind::Chord) => dictation_hotkey.kbd_label(),
                                    _ => "Space".to_owned(),
                                }
                            } else {
                                "Space".to_owned()
                            };
                            rsx! {
                                span { class: "listening-label min-w-0 truncate inline-flex items-center gap-1.5 text-red text-[11.5px] whitespace-nowrap",
                                    "data-state": "recording",
                                    span { class: "size-[7px] rounded-full bg-red animate-pulse" }
                                    if fast_start {
                                        "Recording {elapsed / 60}:{elapsed % 60:02}"
                                    } else if hold_talking() {
                                        "listening… {elapsed / 60}:{elapsed % 60:02}"
                                    } else {
                                        "Listening {elapsed / 60}:{elapsed % 60:02}"
                                    }
                                    if hold_talking() {
                                        span { class: "text-faint", " · release " span { class: "kbd", "{release_hint}" } " · " span { class: "kbd", "Esc" } " cancel" }
                                    } else {
                                        span { class: "text-faint", " · click the mic when done · " span { class: "kbd", "Esc" } " cancel" }
                                    }
                                }
                            }
                        }
                    } else if crate::dictation_queue::dictation_queue_flag() && log.is_some_and(|l| (l.dictation_pending)() > 0) {
                        {
                            let n = log.map(|l| (l.dictation_pending)()).unwrap_or(0);
                            let will_send = pending_send();
                            rsx! {
                                span { class: "dictation-transcribing min-w-0 truncate inline-flex items-center gap-1.5 text-blue text-[11.5px] whitespace-nowrap",
                                    "data-pending": "{n}",
                                    "data-mic": "closed",
                                    "data-send-pending": if will_send { "yes" } else { "no" },
                                    title: if will_send { "Mic closed — will send as soon as transcription finishes (Esc to cancel)" } else { "Mic closed — transcribing" },
                                    span { class: "size-[6px] rounded-full bg-blue animate-pulse" }
                                    if will_send {
                                        if n > 1 { "Transcribing ({n})… will send" } else { "Transcribing… will send" }
                                        button {
                                            class: "dictation-cancel-send text-faint hover:text-fg underline underline-offset-2 cursor-pointer ml-1",
                                            title: "Cancel automatic send (Esc)",
                                            onclick: move |_| {
                                                pending_send.set(false);
                                                pending_send_note.set(None);
                                            },
                                            "Cancel"
                                        }
                                        span { class: "kbd", "Esc" }
                                    } else if n > 1 {
                                        "Transcribing ({n})…"
                                    } else {
                                        "Transcribing…"
                                    }
                                }
                            }
                        }
                    }
                    }
                    div { class: "ml-auto flex items-center gap-2 shrink-0",
                    // The paperclip: images or files from a dialog; paste and drop do the same.
                    button {
                        class: "attach-btn h-[30px] inline-flex items-center gap-[7px] pl-2 pr-1.5 rounded-lg border border-line2 bg-card text-fg-dim cursor-pointer hover:text-fg hover:border-blue/60",
                        disabled: !enabled,
                        title: "Attach images or files (or paste them, or drop them on the box)",
                        "aria-label": "Attach images or files",
                        onclick: {
                            let open_picker = open_picker.clone();
                            move |_| open_picker()
                        },
                        super::Glyph { name: "clip" }
                        span { class: "kbd", "Alt U" }
                    }
                    // The microphone: push-to-talk hotkey / hold Space, or click to start and stop.
                    {
                        let fast_opening = fast_start && listening && (dictation.asking || !dictation.receiving_audio);
                        let fast_recording = fast_start && listening && dictation.receiving_audio;
                        let mic_btn_class = if fast_opening {
                            "mic-btn h-[30px] inline-flex items-center gap-[7px] pl-2 pr-1.5 rounded-lg border border-yellow/60 bg-yellow/10 text-yellow cursor-pointer"
                        } else if listening {
                            "mic-btn h-[30px] inline-flex items-center gap-[7px] pl-2 pr-1.5 rounded-lg border border-red/60 bg-red/10 text-red cursor-pointer"
                        } else {
                            "mic-btn h-[30px] inline-flex items-center gap-[7px] pl-2 pr-1.5 rounded-lg border border-line2 bg-card text-fg-dim cursor-pointer"
                        };
                        let mic_state = if fast_opening {
                            "opening"
                        } else if listening {
                            "recording"
                        } else {
                            "idle"
                        };
                        let mic_kbd = if !dictation_on {
                            "off".to_owned()
                        } else if fast_start {
                            dictation_hotkey.kbd_label()
                        } else {
                            "hold Space".to_owned()
                        };
                        let mic_title = if listening {
                            "Stop listening · Esc throws the words away".to_owned()
                        } else if !dictation_on {
                            "Dictation is off in Settings › Dictation".to_owned()
                        } else if !dictation_chosen {
                            "Choose a dictation model in Settings › Dictation".to_owned()
                        } else if fast_start {
                            format!("Dictate (or hold {} anywhere, or hold Space)", dictation_hotkey.display_label())
                        } else {
                            "Dictate (or hold Space in the box)".to_owned()
                        };
                        rsx! {
                            button {
                                class: "{mic_btn_class}",
                                "data-state": "{mic_state}",
                                disabled: !enabled || (!dictation_on && !listening),
                                title: "{mic_title}",
                                onmousedown: move |e| {
                                    // Keep the textarea's focus and highlighted selection intact through the mic click.
                                    e.prevent_default();
                                },
                                onclick: {
                                    let area_mic = area.clone();
                                    move |_| {
                                        if !listening && crate::dictation_queue::dictation_queue_flag() {
                                            let orig = text.peek();
                                            let anc = capture_selection(&area_mic, &orig, true);
                                            anchor.set(Some(anc.clone()));
                                            base_set(Some((anc, 0)));
                                        }
                                        on_intent.call(if listening { ChatIntent::StopDictation { discard: false } } else { ChatIntent::StartDictation });
                                    }
                                },
                                svg { width: "16", height: "16", view_box: "0 0 16 16", "aria-hidden": "true",
                                    rect { x: "5.6", y: "1.8", width: "4.8", height: "8", rx: "2.4", fill: "none", stroke: "currentColor", stroke_width: "1.4" }
                                    path { d: "M3.4 7.6a4.6 4.6 0 0 0 9.2 0M8 12.2v2.2", fill: "none", stroke: "currentColor", stroke_width: "1.4", stroke_linecap: "round" }
                                }
                                if (fast_start && fast_recording) || (!fast_start && listening) {
                                    span { class: "mic-level flex items-end gap-[2px] h-3",
                                        for i in 0..6usize {
                                            span { key: "{i}", class: if i * 2 < level_bars { "w-[3px] bg-red rounded-sm" } else { "w-[3px] bg-red/25 rounded-sm" }, style: "height: {4 + i * 2}px" }
                                        }
                                    }
                                }
                                span { class: "kbd", "{mic_kbd}" }
                            }
                        }
                    }
                    if matches!(turn, TurnState::Stopping) {
                        span { class: "h-[30px] px-3 inline-flex items-center text-faint text-[12.5px]", "Stopping…" }
                    } else if running {
                        button {
                            class: "h-[30px] px-3 rounded-lg border border-red text-red text-[12.5px] cursor-pointer",
                            "data-stop": "turn",
                            onclick: move |_| if let Some(s) = stop_session.clone() { on_intent.call(ChatIntent::Cancel { session_id: s }) },
                            "Stop"
                        }
                    } else {
                        if held_open || others_working {
                            button {
                                class: "stop-btn h-[30px] px-3 rounded-lg border border-red text-red text-[12.5px] cursor-pointer",
                                // What it stops: a turn held for its agents, or only what the turn left working.
                                "data-stop": if held_open { "held" } else { "others" },
                                title: if held_open { "Stop the turn and its agents (Esc Esc)" } else { "Stop its sub-agents (Esc Esc)" },
                                onclick: move |_| if let Some(s) = stop_session.clone() { on_intent.call(ChatIntent::Cancel { session_id: s }) },
                                "Stop"
                            }
                        }
                        button {
                            class: if enabled && !listening && !send_held { "send-btn size-[30px] shrink-0 rounded-lg bg-blue text-bg grid place-items-center text-[15px] cursor-pointer" } else { "send-btn size-[30px] shrink-0 rounded-lg bg-line text-faint grid place-items-center text-[15px]" },
                            disabled: !enabled || listening || send_held,
                            title: held.clone().unwrap_or_else(|| "Send (Enter)".into()),
                            onclick: move |_| send(()),
                            "↑"
                        }
                    }
                    }
                }
            }
        }
    }
}

/// "Accept all in this chat" is on: the chip by the mode, Turn off ending it at once.
#[component]
fn AcceptAllChip(session: String) -> Element {
    let Some(ctx) = try_use_context::<crate::perms::PermsCtx>() else { return rsx! {} };
    rsx! {
        // Compact, so the agent's model name and the mode keep their room: the full words in its title.
        span { class: "accept-all-chip shrink-0 inline-flex items-center gap-1.5 h-[26px] pl-2 pr-1 rounded-[13px] bg-yellow/10 border border-yellow/40 text-yellow text-[12px] font-semibold whitespace-nowrap",
            title: "Accept all in this chat: every call here is allowed until you turn it off",
            span { class: "size-2 rounded-full bg-yellow" }
            "Accept all"
            button { class: "accept-all-off h-5 px-2 rounded-[10px] border border-yellow/50 text-[11px] font-semibold cursor-pointer hover:bg-yellow/20",
                title: "Turn off accept all in this chat",
                onclick: move |_| ctx.send.call(wire::perms::PermissionsOp::AcceptAll { session_id: session.clone(), on: false }),
                "Off"
            }
        }
    }
}

#[cfg(test)]
mod resize_fast_path_tests {
    use super::{can_skip_resize_measure, single_line_ascii_cap};

    #[test]
    fn skips_reflow_for_short_single_line_ascii_and_falls_back_when_needed() {
        let cap = single_line_ascii_cap(600.0);
        assert!(cap >= 50 && cap <= 80, "cap={cap}");
        assert!(can_skip_resize_measure("hello world", true, false, cap));
        assert!(can_skip_resize_measure("", true, false, cap));
        // Must measure on newline, non-ASCII, icon toggle, multiline shrink, or overflow past cap.
        assert!(!can_skip_resize_measure("line1\nline2", true, false, cap));
        assert!(!can_skip_resize_measure("hello 😀", true, false, cap));
        assert!(!can_skip_resize_measure("hello", true, true, cap));
        assert!(!can_skip_resize_measure("hello", false, false, cap));
        assert!(!can_skip_resize_measure(&"a".repeat(cap + 1), true, false, cap));
        assert!(!can_skip_resize_measure("hello", true, false, 0));
        assert_eq!(single_line_ascii_cap(80.0), 0);
    }
}
