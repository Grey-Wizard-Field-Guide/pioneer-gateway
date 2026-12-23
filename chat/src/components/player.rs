//! The player interface: what the viewer over the chat, Code's view
//! and the Browser pane use to play a video or a sound. They speak only to [`Player`] (open, play, pause,
//! seek, skip, speed, volume, full screen, close, and its [`PlayerState`]) and draw it with
//! [`MediaPlayer`]; nothing outside this file knows what plays it.
//!
//! Today's one implementation is the browser's media element ([`WebPlayer`]: `<video>`, or `<audio>` for a
//! sound), without the browser's own controls: the Editor draws its own ("it
//! doesn't allow any ability to fast forward or scrub … that should ideally be better"): a scrub bar with
//! the time and the time under the pointer, play, skip 10 s back and forward, speed, volume and mute, and
//! full screen for a video; the keys of a shipped player ([`media_key`]). The controls speak only to the
//! [`Player`], so the native targets of the 0.2–0.3 refactor (Dioxus desktop and native, Bevy's 3D views),
//! which have no `<video>`, plug in as another surface that takes the same commands and reports the same
//! state, without the viewer, the controls or the keys changing.
//!
//! Commands go in as a queue the surface drains; the state comes back as the surface reports it
//! (a stream each way, never request and reply).

use dioxus::prelude::*;

/// Where a player is.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Phase {
    /// Opened; nothing known of it yet.
    #[default]
    Loading,
    Paused,
    Playing,
    Ended,
    /// It can't play here (`PlayerState::error` says why).
    Failed,
}

impl Phase {
    pub fn word(self) -> &'static str {
        match self {
            Phase::Loading => "loading",
            Phase::Paused => "paused",
            Phase::Playing => "playing",
            Phase::Ended => "ended",
            Phase::Failed => "failed",
        }
    }
}

/// What a player reports.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerState {
    pub phase: Phase,
    /// Where it is, in seconds.
    pub at: f64,
    /// How long it is, once known.
    pub duration: Option<f64>,
    /// Its picture's size in pixels, once known (none for a sound).
    pub size: Option<(u32, u32)>,
    /// Why it can't play, in plain words.
    pub error: Option<String>,
    /// Its speed (1 is normal).
    pub rate: f64,
    /// Its volume, 0 to 1.
    pub volume: f64,
    pub muted: bool,
    /// How far it is loaded on from where it plays, in seconds.
    pub loaded: f64,
    /// Shown full screen.
    pub full: bool,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self { phase: Phase::Loading, at: 0.0, duration: None, size: None, error: None, rate: 1.0, volume: 1.0, muted: false, loaded: 0.0, full: false }
    }
}

/// What a player is told.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Open(String),
    Play,
    Pause,
    /// To a place, in seconds.
    Seek(f64),
    /// From where it is, in seconds (back when negative).
    Skip(f64),
    Rate(f64),
    Volume(f64),
    Mute(bool),
    /// Full screen, or back from it.
    FullScreen,
    Close,
}

/// The speeds offered, slowest first.
pub const RATES: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
/// What ← → skip (seconds); J L and the skip buttons skip [`SKIP_LONG`].
pub const SKIP_SHORT: f64 = 5.0;
pub const SKIP_LONG: f64 = 10.0;
/// The volume and mute last chosen, kept in this browser (a player opens at them).
const VOLUME_KEY: &str = "agent-chat.player-volume";

/// The player interface: commands in, state out.
#[derive(Clone, Copy, PartialEq)]
pub struct Player {
    state: Signal<PlayerState>,
    commands: Signal<Vec<Command>>,
}

/// A player of this component's own.
pub fn use_player() -> Player {
    let state = use_signal(PlayerState::default);
    let commands = use_signal(Vec::new);
    // A surface taken out of the page stops by itself (the browser pauses a media element removed from
    // its document), so its owner going needs no command.
    Player { state, commands }
}

fn kept_volume() -> (f64, bool) {
    let v = web_sys::window().and_then(|w| w.local_storage().ok().flatten()).and_then(|s| s.get_item(VOLUME_KEY).ok().flatten()).unwrap_or_default();
    let (vol, muted) = v.split_once(',').unwrap_or((&v, ""));
    (vol.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)).unwrap_or(1.0), muted == "muted")
}

fn keep_volume(vol: f64, muted: bool) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(VOLUME_KEY, &format!("{vol:.2},{}", if muted { "muted" } else { "on" }));
    }
}

impl Player {
    fn send(&mut self, c: Command) {
        self.commands.write().push(c);
    }
    pub fn open(&mut self, url: &str) {
        let (volume, muted) = kept_volume();
        self.state.set(PlayerState { volume, muted, ..PlayerState::default() });
        self.send(Command::Open(url.to_owned()));
        self.send(Command::Volume(volume));
        self.send(Command::Mute(muted));
    }
    pub fn play(&mut self) {
        self.send(Command::Play);
    }
    pub fn pause(&mut self) {
        self.send(Command::Pause);
    }
    /// Play if it isn't playing, else pause (Space, K, the play button).
    pub fn toggle(&mut self) {
        let phase = self.state.peek().phase;
        match phase {
            Phase::Playing => self.pause(),
            Phase::Failed => {}
            _ => self.play(),
        }
    }
    pub fn seek(&mut self, secs: f64) {
        self.send(Command::Seek(secs.max(0.0)));
    }
    pub fn skip(&mut self, secs: f64) {
        self.send(Command::Skip(secs));
    }
    pub fn set_rate(&mut self, r: f64) {
        self.send(Command::Rate(r));
    }
    /// The next speed up (`faster`) or down.
    pub fn step_rate(&mut self, faster: bool) {
        let now = self.state.peek().rate;
        let next = if faster { RATES.iter().copied().find(|r| *r > now + 1e-6) } else { RATES.iter().rev().copied().find(|r| *r < now - 1e-6) };
        if let Some(r) = next {
            self.set_rate(r);
        }
    }
    pub fn set_volume(&mut self, v: f64) {
        let v = v.clamp(0.0, 1.0);
        self.send(Command::Volume(v));
        // Moving the volume up from silence is hearing it again.
        if v > 0.0 && self.state.peek().muted {
            self.send(Command::Mute(false));
        }
    }
    pub fn toggle_mute(&mut self) {
        let m = self.state.peek().muted;
        self.send(Command::Mute(!m));
    }
    pub fn full_screen(&mut self) {
        self.send(Command::FullScreen);
    }
    pub fn close(&mut self) {
        self.send(Command::Close);
    }
    /// Its state (subscribes the caller).
    pub fn state(&self) -> PlayerState {
        self.state.read().clone()
    }
}

/// The player's keys, as shipped players have them: Space and K play and pause; ← → skip 5 s, J L 10 s;
/// Home and End, 0–9 a tenth of the way each; < > the speed; ↑ ↓ the volume; M mute; F full screen (a
/// video). True when the key was the player's. Shift ← → are left to the caller (the viewer steps through
/// the chat's videos and sounds with them).
pub fn media_key(player: &mut Player, e: &KeyboardEvent, video: bool) -> bool {
    let m = e.modifiers();
    if m.ctrl() || m.meta() || m.alt() {
        return false;
    }
    let dur = player.state.peek().duration;
    match e.key() {
        Key::ArrowLeft | Key::ArrowRight if m.shift() => false,
        Key::ArrowLeft => {
            player.skip(-SKIP_SHORT);
            true
        }
        Key::ArrowRight => {
            player.skip(SKIP_SHORT);
            true
        }
        Key::ArrowUp => {
            let v = player.state.peek().volume;
            player.set_volume(v + 0.1);
            true
        }
        Key::ArrowDown => {
            let v = player.state.peek().volume;
            player.set_volume(v - 0.1);
            true
        }
        Key::Home => {
            player.seek(0.0);
            true
        }
        Key::End => {
            if let Some(d) = dur {
                player.seek(d);
            }
            true
        }
        Key::Character(c) => match c.as_str() {
            " " | "k" | "K" => {
                player.toggle();
                true
            }
            "j" | "J" => {
                player.skip(-SKIP_LONG);
                true
            }
            "l" | "L" => {
                player.skip(SKIP_LONG);
                true
            }
            "<" => {
                player.step_rate(false);
                true
            }
            ">" => {
                player.step_rate(true);
                true
            }
            "m" | "M" => {
                player.toggle_mute();
                true
            }
            "f" | "F" if video => {
                player.full_screen();
                true
            }
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                if let Some(t) = dur {
                    player.seek(t * f64::from(d.as_bytes()[0] - b'0') / 10.0);
                }
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// A player as the Editor shows it: the surface (the picture, for a video) and its controls. A video's
/// controls lie over the bottom of its picture and step aside while it plays and the pointer rests; a
/// sound's sit in a quiet card with its name. A video fills what it is put in.
#[component]
pub fn MediaPlayer(player: Player, #[props(default)] sound: bool, #[props(default)] name: String, #[props(default)] class: String) -> Element {
    let st = player.state();
    let mut idle = use_signal(|| false);
    let mut moved = use_signal(|| 0u32);
    let mut wake = move || {
        let n = *moved.peek() + 1;
        moved.set(n);
        if *idle.peek() {
            idle.set(false);
        }
        spawn(async move {
            crate::clock::sleep_ms(2500).await;
            if *moved.peek() == n {
                idle.set(true);
            }
        });
    };
    let resting = idle() && st.phase == Phase::Playing;
    let kind = if sound { "sound" } else { "video" };
    let mut p = player;
    rsx! {
        if sound {
            div { class: "media-player {class} relative w-full max-w-[640px] flex flex-col gap-5 px-5 pt-5 pb-3 rounded-[12px] border border-line2 bg-panel shadow-[0_8px_32px_rgba(0,0,0,0.45)]",
                "data-kind": "{kind}", "data-phase": "{st.phase.word()}", "data-at": "{st.at:.2}", "data-duration": "{st.duration.unwrap_or(0.0):.2}",
                "data-rate": "{st.rate}", "data-muted": if st.muted { "yes" } else { "no" },
                onclick: move |e: MouseEvent| e.stop_propagation(),
                PlayerSurface { player, sound: true }
                div { class: "flex items-center gap-3.5 min-w-0",
                    button { class: "mc-play mc-big-play size-12 shrink-0 grid place-items-center rounded-full bg-fg text-bg cursor-pointer hover:bg-fg-strong transition-colors",
                        title: if st.phase == Phase::Playing { "Pause (Space or K)" } else { "Play (Space or K)" },
                        "aria-label": if st.phase == Phase::Playing { "Pause" } else { "Play" },
                        onclick: move |e: MouseEvent| { e.stop_propagation(); p.toggle() },
                        if st.phase == Phase::Playing { Icon { name: "pause", size: 20 } } else { Icon { name: "play", size: 20 } }
                    }
                    div { class: "min-w-0 flex flex-col gap-1",
                        span { class: "media-sound-name truncate text-[13.5px] text-fg-strong font-medium", title: "{name}", "{name}" }
                        span { class: "text-[11.5px] text-faint tabular-nums",
                            "Sound"
                            if let Some(d) = st.duration { " · {clock(d)}" }
                            if (st.rate - 1.0).abs() > 1e-6 { " · {rate_word(st.rate)}" }
                        }
                    }
                }
                Controls { player, video: false }
            }
        } else {
            // Not clipped: the speed menu may reach above a short picture.
            div { class: "media-player {class} group/mp relative w-full h-full rounded-[6px] bg-black select-none",
                class: if resting { "cursor-none" },
                "data-kind": "{kind}", "data-phase": "{st.phase.word()}", "data-at": "{st.at:.2}", "data-duration": "{st.duration.unwrap_or(0.0):.2}",
                "data-rate": "{st.rate}", "data-muted": if st.muted { "yes" } else { "no" }, "data-resting": if resting { "yes" } else { "no" },
                onmousemove: move |_| wake(),
                onmouseleave: move |_| idle.set(true),
                // A click on the picture plays and pauses; a double click is full screen (as shipped players do).
                onclick: move |e: MouseEvent| { e.stop_propagation(); p.toggle() },
                ondoubleclick: move |e: MouseEvent| { e.stop_propagation(); p.full_screen() },
                PlayerSurface { player, class: "block w-full h-full object-contain rounded-[6px]" }
                div { class: "media-chrome absolute inset-x-0 bottom-0 pt-14 px-3 pb-1.5 rounded-b-[6px] bg-gradient-to-t from-black/80 via-black/40 to-transparent transition-opacity duration-200",
                    class: if resting { "opacity-0 pointer-events-none" } else { "opacity-100" },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                    Controls { player, video: true }
                }
            }
        }
    }
}

fn rate_item_tone(r: f64, now: f64) -> &'static str {
    if (r - now).abs() < 1e-6 { "text-fg-strong" } else { "text-fg-dim" }
}

/// A rate as the button says it: 1×, 1.5×, 0.75×.
fn rate_word(r: f64) -> String {
    let s = format!("{r:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}×")
}

/// The controls (they speak only to the player): the scrub bar, then play, skip back and forward, the
/// time, the speed, the volume and (a video) full screen.
#[component]
fn Controls(player: Player, video: bool) -> Element {
    let st = player.state();
    let mut rates_open = use_signal(|| false);
    let mut rate_btn = use_signal(|| None::<web_sys::Element>);
    let dur = st.duration.unwrap_or(0.0);
    let hover_bg = if video { "hover:bg-white/15" } else { "hover:bg-card" };
    let btn = format!("size-8 shrink-0 grid place-items-center rounded-[7px] cursor-pointer {hover_bg} focus-visible:outline focus-visible:outline-1 focus-visible:outline-blue disabled:opacity-40 disabled:cursor-default");
    let tone = if video { "text-white/90 hover:text-white" } else { "text-fg-dim hover:text-fg" };
    let shown_volume = if st.muted { 0.0 } else { st.volume };
    let vol_icon = if st.muted || st.volume <= 0.001 { "muted" } else if st.volume < 0.5 { "volume-low" } else { "volume" };
    let full_icon: &'static str = if st.full { "unfull" } else { "full" };
    let rate_tone = if (st.rate - 1.0).abs() > 1e-6 { "text-blue" } else { tone };
    let mut p = player;
    rsx! {
        div { class: "media-controls flex flex-col gap-0.5", onclick: move |e: MouseEvent| e.stop_propagation(),
            Scrub { player, video }
            div { class: "mc-row h-9 flex items-center gap-0.5",
                // A sound's play button is its card's large one.
                if video {
                    button { class: "mc-play {btn} {tone}", title: if st.phase == Phase::Playing { "Pause (Space or K)" } else { "Play (Space or K)" },
                        "aria-label": if st.phase == Phase::Playing { "Pause" } else { "Play" },
                        disabled: st.phase == Phase::Failed,
                        onclick: move |e: MouseEvent| { e.stop_propagation(); p.toggle() },
                        if st.phase == Phase::Playing { Icon { name: "pause", size: 18 } } else { Icon { name: "play", size: 18 } }
                    }
                }
                button { class: "mc-back {btn} {tone}", title: "Back 10 seconds (J; ← 5 seconds)", "aria-label": "Back 10 seconds",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); p.skip(-SKIP_LONG) },
                    Icon { name: "back10", size: 22 } }
                button { class: "mc-fwd {btn} {tone}", title: "Forward 10 seconds (L; → 5 seconds)", "aria-label": "Forward 10 seconds",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); p.skip(SKIP_LONG) },
                    Icon { name: "fwd10", size: 22 } }
                span { class: "mc-time ml-2 text-[12px] tabular-nums whitespace-nowrap",
                    span { class: if video { "text-white" } else { "text-fg" }, "{clock_at(st.at)}" }
                    span { class: if video { "text-white/60" } else { "text-faint" }, " / {clock(dur)}" }
                }
                span { class: "flex-1" }
                div { class: "mc-rate-wrap relative",
                    button { class: "mc-rate h-8 min-w-[44px] px-2 shrink-0 rounded-[7px] text-[12px] font-medium tabular-nums cursor-pointer {hover_bg} focus-visible:outline focus-visible:outline-1 focus-visible:outline-blue {rate_tone}",
                        title: "Speed (< slower, > faster)", "aria-label": "Speed", "aria-expanded": if rates_open() { "true" } else { "false" },
                        onmounted: move |e: MountedEvent| {
                            use dioxus::web::WebEventExt;
                            rate_btn.set(Some(e.as_web_event()));
                        },
                        onclick: move |e: MouseEvent| { e.stop_propagation(); rates_open.toggle() },
                        "{rate_word(st.rate)}"
                    }
                    if rates_open() {
                        super::chat_actions::MenuBox { class: "mc-rate-menu absolute bottom-full right-0 mb-2 z-20 min-w-[112px] py-1 rounded-[9px] border border-line2 bg-panel shadow-[0_8px_28px_rgba(0,0,0,0.55)] text-[12.5px]",
                            role: "menu",
                            for r in RATES.iter().rev().copied() {
                                button { key: "{r}", class: "w-full h-7 px-3 flex items-center gap-2 text-left cursor-pointer hover:bg-card {rate_item_tone(r, st.rate)}",
                                    role: "menuitemradio", "data-rate": "{r}",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        p.set_rate(r);
                                        rates_open.set(false);
                                        // The menu goes; the keys stay the player's (focus back on its button).
                                        if let Some(b) = rate_btn.peek().as_ref().and_then(|b| wasm_bindgen::JsCast::dyn_ref::<web_sys::HtmlElement>(b)) {
                                            let _ = b.focus();
                                        }
                                    },
                                    span { class: "w-3 text-blue", if (r - st.rate).abs() < 1e-6 { "✓" } }
                                    span { {if (r - 1.0).abs() < 1e-6 { "Normal".to_owned() } else { rate_word(r) }} }
                                }
                            }
                        }
                    }
                }
                div { class: "mc-vol group/vol flex items-center",
                    button { class: "mc-mute {btn} {tone}", title: if st.muted { "Unmute (M)" } else { "Mute (M)" }, "aria-label": if st.muted { "Unmute" } else { "Mute" },
                        onclick: move |e: MouseEvent| { e.stop_propagation(); p.toggle_mute() },
                        Icon { name: vol_icon, size: 18 } }
                    input { class: "mc-volume w-0 opacity-0 group-hover/vol:w-20 group-hover/vol:opacity-100 focus:w-20 focus:opacity-100 transition-all duration-150 h-1 mx-1 accent-blue cursor-pointer",
                        r#type: "range", min: "0", max: "1", step: "0.05", value: "{shown_volume}", "aria-label": "Volume (↑ ↓)",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        oninput: move |e: FormEvent| { if let Ok(v) = e.value().parse::<f64>() { p.set_volume(v) } },
                    }
                }
                if video {
                    button { class: "mc-full {btn} {tone}", title: if st.full { "Leave full screen (F)" } else { "Full screen (F)" }, "aria-label": "Full screen",
                        onclick: move |e: MouseEvent| { e.stop_propagation(); p.full_screen() },
                        Icon { name: full_icon, size: 18 } }
                }
            }
        }
    }
}

/// The scrub bar: where it is and how far it is loaded; the time under the pointer; a press goes there,
/// a drag follows the pointer and plays on from where it is let go.
#[component]
fn Scrub(player: Player, video: bool) -> Element {
    let st = player.state();
    let mut rail = use_signal(|| None::<web_sys::Element>);
    let mut hover = use_signal(|| None::<f64>);
    let mut drag = use_signal(|| None::<f64>);
    let dur = st.duration.unwrap_or(0.0);
    let frac_at = move |x: f64| -> Option<f64> {
        let r = rail.peek().as_ref()?.get_bounding_client_rect();
        (r.width() > 0.0).then(|| ((x - r.left()) / r.width()).clamp(0.0, 1.0))
    };
    let shown = drag().map(|f| f * dur).unwrap_or(st.at);
    let pct = |t: f64| if dur > 0.0 { (t / dur * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    let (played, loaded) = (pct(shown), pct(st.loaded.max(shown)));
    let mut p = player;
    let base = if video { "bg-white/25" } else { "bg-line2" };
    let fill_loaded = if video { "bg-white/40" } else { "bg-fg/25" };
    rsx! {
        div { class: "mc-scrub group/scrub relative h-4 flex items-center cursor-pointer touch-none",
            role: "slider", tabindex: "-1", "aria-label": "Position",
            "aria-valuemin": "0", "aria-valuemax": "{dur:.2}", "aria-valuenow": "{shown:.2}", "aria-valuetext": "{clock_at(shown)} of {clock(dur)}",
            "data-dragging": if drag().is_some() { "yes" } else { "no" },
            onmounted: move |e: MountedEvent| {
                use dioxus::web::WebEventExt;
                rail.set(Some(e.as_web_event()));
            },
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onpointerdown: move |e: PointerEvent| {
                e.stop_propagation();
                if dur <= 0.0 {
                    return;
                }
                if let Some(f) = frac_at(e.client_coordinates().x) {
                    use dioxus::web::WebEventExt;
                    if let Some(el) = rail.peek().as_ref() {
                        let _ = el.set_pointer_capture(e.as_web_event().pointer_id());
                    }
                    drag.set(Some(f));
                    p.seek(f * dur);
                }
            },
            onpointermove: move |e: PointerEvent| {
                let f = frac_at(e.client_coordinates().x);
                hover.set(f);
                if drag.peek().is_some() {
                    if let Some(f) = f {
                        drag.set(Some(f));
                        p.seek(f * dur);
                    }
                }
            },
            onpointerup: move |e: PointerEvent| {
                if drag.peek().is_some() {
                    if let Some(f) = frac_at(e.client_coordinates().x) {
                        p.seek(f * dur);
                    }
                }
                drag.set(None);
            },
            onpointercancel: move |_| drag.set(None),
            onpointerleave: move |_| hover.set(None),
            div { class: "mc-rail absolute inset-x-0 top-1/2 -translate-y-1/2 h-[3px] group-hover/scrub:h-[5px] rounded-full overflow-hidden transition-[height] duration-100 {base}",
                div { class: "mc-loaded absolute inset-y-0 left-0 {fill_loaded}", style: "width: {loaded}%" }
                div { class: "mc-played absolute inset-y-0 left-0 bg-blue", style: "width: {played}%" }
            }
            div { class: "mc-thumb absolute top-1/2 size-3 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white shadow-[0_0_0_3px_rgba(0,0,0,0.25)] group-hover/scrub:scale-100 transition-transform duration-100",
                class: if drag().is_some() { "scale-100" } else { "scale-0" },
                style: "left: {played}%" }
            if let Some(h) = hover() {
                div { class: "mc-hover pointer-events-none absolute bottom-full mb-1.5 -translate-x-1/2 px-1.5 py-0.5 rounded-[5px] bg-black/85 border border-white/10 text-white text-[11px] tabular-nums whitespace-nowrap",
                    style: "left: {h * 100.0}%", "{clock_at(h * dur)}" }
            }
        }
    }
}

/// The player's icons (filled, as players draw them).
#[component]
fn Icon(name: &'static str, #[props(default = 16)] size: u32) -> Element {
    rsx! {
        svg { class: "shrink-0", width: "{size}", height: "{size}", view_box: "0 0 24 24", fill: "currentColor", "aria-hidden": "true",
            match name {
                "play" => rsx! { path { d: "M8 5.14v13.72a1 1 0 0 0 1.52.85l10.6-6.86a1 1 0 0 0 0-1.7L9.52 4.29A1 1 0 0 0 8 5.14Z" } },
                "pause" => rsx! { rect { x: "6", y: "5", width: "4", height: "14", rx: "1" } rect { x: "14", y: "5", width: "4", height: "14", rx: "1" } },
                "back10" => rsx! {
                    path { d: "M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round", stroke_linejoin: "round" }
                    path { d: "M3.5 3.5v5h5", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round", stroke_linejoin: "round" }
                    text { x: "12.4", y: "15.3", font_size: "8.2", font_weight: "700", text_anchor: "middle", font_family: "system-ui, sans-serif", letter_spacing: "-0.3", "10" }
                },
                "fwd10" => rsx! {
                    path { d: "M20.5 12a8.5 8.5 0 1 1-2.5-6l2.5 2.5", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round", stroke_linejoin: "round" }
                    path { d: "M20.5 3.5v5h-5", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round", stroke_linejoin: "round" }
                    text { x: "11.6", y: "15.3", font_size: "8.2", font_weight: "700", text_anchor: "middle", font_family: "system-ui, sans-serif", letter_spacing: "-0.3", "10" }
                },
                "volume" => rsx! {
                    path { d: "M4 9.5v5a1 1 0 0 0 1 1h3l4.3 3.6A1 1 0 0 0 14 18.3V5.7a1 1 0 0 0-1.7-.8L8 8.5H5a1 1 0 0 0-1 1Z" }
                    path { d: "M16.5 8.5a5 5 0 0 1 0 7M19 6a8.5 8.5 0 0 1 0 12", fill: "none", stroke: "currentColor", stroke_width: "1.8", stroke_linecap: "round" }
                },
                "volume-low" => rsx! {
                    path { d: "M4 9.5v5a1 1 0 0 0 1 1h3l4.3 3.6A1 1 0 0 0 14 18.3V5.7a1 1 0 0 0-1.7-.8L8 8.5H5a1 1 0 0 0-1 1Z" }
                    path { d: "M16.5 8.5a5 5 0 0 1 0 7", fill: "none", stroke: "currentColor", stroke_width: "1.8", stroke_linecap: "round" }
                },
                "muted" => rsx! {
                    path { d: "M4 9.5v5a1 1 0 0 0 1 1h3l4.3 3.6A1 1 0 0 0 14 18.3V5.7a1 1 0 0 0-1.7-.8L8 8.5H5a1 1 0 0 0-1 1Z" }
                    path { d: "M17 9.5l5 5M22 9.5l-5 5", fill: "none", stroke: "currentColor", stroke_width: "1.8", stroke_linecap: "round" }
                },
                "full" => rsx! { path { d: "M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round" } },
                "unfull" => rsx! { path { d: "M9 4v4a1 1 0 0 1-1 1H4M20 9h-4a1 1 0 0 1-1-1V4M15 20v-4a1 1 0 0 1 1-1h4M4 15h4a1 1 0 0 1 1 1v4", fill: "none", stroke: "currentColor", stroke_width: "2", stroke_linecap: "round" } },
                _ => rsx! {},
            }
        }
    }
}

/// Where a player draws. Today the browser's media element; a native surface plugs in here.
#[component]
pub fn PlayerSurface(player: Player, #[props(default)] class: String, #[props(default)] sound: bool) -> Element {
    rsx! { WebPlayer { player, class, sound } }
}

/// The browser's player: `<video>` (or `<audio>` for a sound) without its own controls, driven by the
/// commands and reporting its state.
#[component]
fn WebPlayer(player: Player, class: String, sound: bool) -> Element {
    use wasm_bindgen::JsCast;
    let mut el = use_signal(|| None::<web_sys::HtmlMediaElement>);
    let Player { mut state, mut commands } = player;
    // Drain the commands once the element is in the page.
    use_effect(move || {
        let queued = commands.read().clone();
        let Some(v) = el.read().clone() else { return };
        if queued.is_empty() {
            return;
        }
        commands.write().clear();
        let dur = |v: &web_sys::HtmlMediaElement| {
            let d = v.duration();
            (d.is_finite() && d > 0.0).then_some(d)
        };
        for c in queued {
            match c {
                Command::Open(url) => {
                    v.set_src(&url);
                    v.load();
                }
                Command::Play => {
                    // The browser answers a promise; a refusal (a format it can't play) is the error
                    // event's to report, so it is caught here, never left unhandled.
                    if v.ended() {
                        v.set_current_time(0.0);
                    }
                    if let Ok(p) = v.play() {
                        wasm_bindgen_futures::spawn_local(async move {
                            let _ = wasm_bindgen_futures::JsFuture::from(p).await;
                        });
                    }
                }
                Command::Pause => {
                    let _ = v.pause();
                }
                Command::Seek(s) => v.set_current_time(dur(&v).map(|d| s.min(d)).unwrap_or(s).max(0.0)),
                Command::Skip(d) => {
                    let to = (v.current_time() + d).max(0.0);
                    v.set_current_time(dur(&v).map(|t| to.min(t)).unwrap_or(to));
                }
                Command::Rate(r) => {
                    v.set_default_playback_rate(r);
                    v.set_playback_rate(r);
                }
                Command::Volume(x) => {
                    v.set_volume(x.clamp(0.0, 1.0));
                    keep_volume(x.clamp(0.0, 1.0), v.muted());
                }
                Command::Mute(m) => {
                    v.set_muted(m);
                    keep_volume(v.volume(), m);
                }
                Command::FullScreen => {
                    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                        if doc.fullscreen_element().is_some() {
                            doc.exit_fullscreen();
                        } else if let Some(b) = v.closest(".media-player").ok().flatten() {
                            let _ = b.request_fullscreen();
                        }
                    }
                }
                Command::Close => {
                    let _ = v.pause();
                    let _ = v.remove_attribute("src");
                    v.load();
                }
            }
        }
        // What the commands changed shows at once (the element's own events follow).
        let mut s = state.peek().clone();
        if s.phase != Phase::Failed {
            s.rate = v.playback_rate();
            s.volume = v.volume();
            s.muted = v.muted();
            if v.ready_state() > 0 {
                s.at = v.current_time();
            }
            if *state.peek() != s {
                state.set(s);
            }
        }
    });
    let mut report = move |at_end: Option<Phase>| {
        let Some(v) = el.peek().clone() else { return };
        let d = v.duration();
        let mut s = state.peek().clone();
        if s.phase == Phase::Failed {
            return;
        }
        s.at = v.current_time();
        s.duration = (d.is_finite() && d > 0.0).then_some(d);
        if let Some(vv) = v.dyn_ref::<web_sys::HtmlVideoElement>() {
            if vv.video_width() > 0 {
                s.size = Some((vv.video_width(), vv.video_height()));
            }
        }
        s.rate = v.playback_rate();
        s.volume = v.volume();
        s.muted = v.muted();
        // How far it is loaded on from where it plays.
        let b = v.buffered();
        s.loaded = (0..b.length())
            .filter_map(|i| Some((b.start(i).ok()?, b.end(i).ok()?)))
            .find(|(a, z)| *a <= s.at + 0.25 && s.at <= *z + 0.25)
            .map(|(_, z)| z)
            .unwrap_or(s.at);
        s.full = web_sys::window().and_then(|w| w.document()).and_then(|d| d.fullscreen_element()).is_some_and(|f| f.contains(Some(v.as_ref())));
        s.phase = match at_end {
            Some(p) => p,
            None if v.ready_state() == 0 => Phase::Loading,
            None if v.ended() => Phase::Ended,
            None if v.paused() => Phase::Paused,
            None => Phase::Playing,
        };
        if *state.peek() != s {
            state.set(s);
        }
    };
    let mut failed = move || {
        let Some(v) = el.peek().clone() else { return };
        // Nothing to report while closed (no address).
        if v.get_attribute("src").is_none() {
            return;
        }
        let why = match v.error().map(|e| e.code()) {
            Some(4) if sound => "Its format isn't one the browser plays; MP3, WAV, Ogg, FLAC and M4A play here",
            Some(4) => "Its format isn't one the browser plays; MP4 (H.264 or AV1) and WebM play here",
            Some(3) => "The browser couldn't decode it",
            Some(2) => "It couldn't be read from where it is",
            _ => "The browser stopped it",
        };
        state.set(PlayerState { phase: Phase::Failed, error: Some(why.to_owned()), ..PlayerState::default() });
    };
    let st = state.read().clone();
    let shown = if st.phase == Phase::Failed { "display: none" } else { "" };
    let mount = move |e: MountedEvent| {
        use dioxus::web::WebEventExt;
        if let Ok(v) = e.as_web_event().dyn_into::<web_sys::HtmlMediaElement>() {
            el.set(Some(v));
        }
    };
    rsx! {
        div { class: "player contents", "data-phase": "{st.phase.word()}", "data-at": "{st.at:.2}",
            "data-duration": "{st.duration.unwrap_or(0.0):.2}",
            if sound {
                audio { class: "{class}", style: "{shown}", preload: "metadata",
                    onmounted: mount,
                    onloadedmetadata: move |_| report(None),
                    ondurationchange: move |_| report(None),
                    ontimeupdate: move |_| report(None),
                    onseeking: move |_| report(None),
                    onseeked: move |_| report(None),
                    onprogress: move |_| report(None),
                    onratechange: move |_| report(None),
                    onvolumechange: move |_| report(None),
                    onplaying: move |_| report(Some(Phase::Playing)),
                    onpause: move |_| report(None),
                    onended: move |_| report(Some(Phase::Ended)),
                    onerror: move |_| failed(),
                }
            } else {
                video { class: "{class}", style: "{shown}", playsinline: true, preload: "metadata",
                    onmounted: mount,
                    onloadedmetadata: move |_| report(None),
                    ondurationchange: move |_| report(None),
                    ontimeupdate: move |_| report(None),
                    onseeking: move |_| report(None),
                    onseeked: move |_| report(None),
                    onprogress: move |_| report(None),
                    onratechange: move |_| report(None),
                    onvolumechange: move |_| report(None),
                    onresize: move |_| report(None),
                    onplaying: move |_| report(Some(Phase::Playing)),
                    onpause: move |_| report(None),
                    onended: move |_| report(Some(Phase::Ended)),
                    onerror: move |_| failed(),
                }
            }
        }
    }
}

/// A length in words: 0:06, 12:40, 1:02:03.
pub fn clock(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A place in words, as a player counts it (whole seconds passed): 0:05 at 5.9 s.
pub fn clock_at(secs: f64) -> String {
    clock(secs.max(0.0).floor())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_read_as_a_clock() {
        assert_eq!(clock(6.0), "0:06");
        assert_eq!(clock(5.6), "0:06");
        assert_eq!(clock(760.0), "12:40");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock_at(5.9), "0:05");
    }

    #[test]
    fn speeds_read_plainly() {
        assert_eq!(rate_word(1.0), "1×");
        assert_eq!(rate_word(1.5), "1.5×");
        assert_eq!(rate_word(0.75), "0.75×");
        assert_eq!(rate_word(2.0), "2×");
    }
}
