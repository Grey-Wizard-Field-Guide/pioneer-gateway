//! Videos play over the chat (the design rule, the web version): a file link to a
//! video, or a video a tool's output names, opens in the overlay pictures open in over
//! that chat's own pane. The bar has the video's name, its place among the chat's videos, its length, its
//! picture's size and its size on disk, Open in Code and ×; Esc, × or a click outside the video closes it,
//! the chat as it was; ← / → step through the chat's videos in the chat's order; Space plays and pauses. A
//! file the browser can't play says so, with Open in Code and its path. Code plays a video opened from its
//! tree in its own view.
//!
//! Sounds too: a sound a chat names plays over the chat in the same viewer and
//! in Code, with the same player (no picture), stepped through with the chat's videos (Shift ← →; ← → skip
//! within it now, as a player's keys do).
//!
//! Everything here plays through the player interface (`player::Player`, drawn by `player::MediaPlayer`);
//! none of it knows the browser's `<video>` or `<audio>` is what plays.

use dioxus::prelude::*;

use super::picture_overlay::{Pic, PictureCtx};
use super::player::{MediaPlayer, Phase, clock, media_key, use_player};
use crate::links::FileLinks;
use crate::model::{ChatIntent, Row, SessionLog, ToolInfo};

/// The video files the overlay and Code play (the Gateway Service serves them with partial fetches).
pub const VIDEO_EXTS: [&str; 5] = ["mp4", "webm", "mov", "mkv", "m4v"];
/// The sound files they play (turn 105; the Gateway Service gives them their audio types).
pub const SOUND_EXTS: [&str; 9] = ["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", "weba"];

fn ext_of(rel: &str) -> String {
    let rel = rel.split(['?', '#']).next().unwrap_or(rel);
    rel.rsplit('/').next().unwrap_or(rel).rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Is `rel` a video?
pub fn is_video(rel: &str) -> bool {
    VIDEO_EXTS.contains(&ext_of(rel).as_str())
}

/// Is `rel` a sound?
pub fn is_sound(rel: &str) -> bool {
    SOUND_EXTS.contains(&ext_of(rel).as_str())
}

/// A video or a sound: played by the player.
pub fn is_media(rel: &str) -> bool {
    is_video(rel) || is_sound(rel)
}

/// The video and sound paths a text names, as written (a `:line` dropped), in its order, once each. Words are split
/// as the chat's file links split them: wrapping punctuation and a sentence's end stay outside.
pub fn named_videos(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '|' | ',' | ';' | '=' | '\\' | '"' | '\'')) {
        let w = w.trim_start_matches(['(', '[', '"', '\'', '<', '{']).trim_end_matches([')', ']', '"', '\'', '>', '}', '.', ':', '!', '?']);
        let (p, _) = crate::links::split_line(w);
        if crate::links::looks_like_path(p) && is_media(p) && !out.iter().any(|x| x == p) {
            out.push(p.to_owned());
        }
    }
    out
}

/// The videos a tool's output names (its output, its text and a command's output), as written.
pub fn tool_output_videos(t: &ToolInfo) -> Vec<String> {
    let mut text = t.raw_output.as_ref().map(wire::shows::output_words).unwrap_or_default();
    for s in &t.text {
        text.push('\n');
        text.push_str(s);
    }
    text.push('\n');
    text.push_str(&t.terminal);
    named_videos(&text)
}

/// The paths a row names that may be videos, in its order: an agent's words; a tool's files (its changes
/// and places) and what its output names.
fn row_videos(r: &Row) -> Vec<String> {
    match r {
        Row::Agent { text } => named_videos(text),
        Row::Tool(t) => {
            let mut v: Vec<String> = t.diffs.iter().map(|d| d.path.clone()).chain(t.locations.iter().map(|(p, _)| p.clone())).filter(|p| is_media(p)).collect();
            v.extend(tool_output_videos(t));
            v
        }
        _ => vec![],
    }
}

/// The chat's videos in the thread's order, once each: those the Gateway Service says are files in the
/// chat's folder (the file links' own answer, so the same access rules).
pub fn chat_videos(log: &SessionLog, links: Option<&FileLinks>, folder: &str, session: &str) -> Vec<Pic> {
    let Some(links) = links else { return vec![] };
    let mut out: Vec<Pic> = Vec::new();
    for r in log.rows.read().iter() {
        for raw in row_videos(&r.read()) {
            if let Some((rel, _)) = links.lookup(session, &raw) {
                if !out.iter().any(|p| p.name == rel) {
                    out.push(video_pic(session, folder, &rel));
                }
            }
        }
    }
    out
}

/// A video of a chat's folder, as the overlay shows it.
pub fn video_pic(session: &str, folder: &str, rel: &str) -> Pic {
    Pic { session: session.to_owned(), url: crate::links::folder_file_url(folder, rel), name: rel.to_owned(), code: Some((folder.to_owned(), rel.to_owned())), video: true }
}

/// The overlay over one chat pane, playing `pic` and stepping through the chat's videos.
#[component]
pub fn VideoOverlay(pane: String, pic: Pic, log: SessionLog, folder: String) -> Element {
    let PictureCtx(mut shown) = use_context::<PictureCtx>();
    let on_intent = use_context::<super::PaneCtx>().on_intent;
    let links = try_use_context::<FileLinks>();
    let all = chat_videos(&log, links.as_ref(), &folder, &pic.session);
    // A video not among them is shown on its own.
    let list: Vec<Pic> = if all.iter().any(|p| p.url == pic.url) { all } else { vec![pic.clone()] };
    let at = list.iter().position(|p| p.url == pic.url).unwrap_or(0);
    let count = (list.len() > 1).then(|| format!("{} of {}", at + 1, list.len()));
    let prev = at.checked_sub(1).and_then(|i| list.get(i).cloned());
    let next = list.get(at + 1).cloned();
    let (p_close, p_step, p_code) = (pane.clone(), pane.clone(), pane.clone());
    let on_close = EventHandler::new(move |_: ()| {
        shown.write().remove(&p_close);
    });
    let on_step = EventHandler::new(move |p: Pic| {
        shown.write().insert(p_step.clone(), p);
    });
    let on_code = pic.code.clone().map(|(folder, path)| {
        EventHandler::new(move |_: ()| {
            shown.write().remove(&p_code);
            on_intent.call(ChatIntent::PictureInCode { folder: folder.clone(), path: path.clone(), from_pane: Some(p_code.clone()) });
        })
    });
    let chat = log.entry.read().shown_name();
    rsx! {
        super::picture_overlay::ViewerFrame { class: "vid-overlay", dialog: if is_sound(&pic.name) { "sound" } else { "video" }, url: pic.url.clone(), on_close,
            for k in std::iter::once(pic.url.clone()) {
                VideoStage { key: "{k}", pic: pic.clone(), chat: chat.clone(), count: count.clone(), prev: prev.clone(), next: next.clone(), on_close, on_step, on_code }
            }
        }
    }
}

/// One video or sound in the overlay: its bar, and the player in the space below it.
#[component]
fn VideoStage(pic: Pic, chat: String, count: Option<String>, prev: Option<Pic>, next: Option<Pic>, on_close: EventHandler<()>, on_step: EventHandler<Pic>, on_code: Option<EventHandler<()>>) -> Element {
    let mut player = use_player();
    let mut bytes = use_signal(|| None::<u64>);
    let sound = is_sound(&pic.name);
    {
        let url = pic.url.clone();
        use_hook(move || {
            // Opened and played: the click that opened it asked to watch it.
            let play_url = crate::link::auth_asset_url_now(&url);
            player.open(&play_url);
            player.play();
            spawn(async move {
                if let Some(n) = super::widgets::bytes_at(&url).await {
                    bytes.set(Some(n));
                }
            });
        });
    }
    let st = player.state();
    let path = pic.code.as_ref().map(|(f, r)| format!("{}/{r}", f.trim_end_matches('/'))).unwrap_or_else(|| pic.name.clone());
    let side = "img-step absolute top-1/2 -translate-y-1/2 size-9 grid place-items-center rounded-full bg-bg/70 border border-line2 text-fg text-[20px] leading-none cursor-pointer opacity-0 group-hover:opacity-100 focus-visible:opacity-100 transition-opacity hover:border-blue z-10";
    let (prev_k, next_k, prev_b, next_b) = (prev.clone(), next.clone(), prev, next);
    let (kind, glyph) = if sound { ("sound", "sound") } else { ("video", "film") };
    let what = if sound { "sounds" } else { "videos" };
    rsx! {
        super::picture_overlay::ViewerBar { kind, glyph, chat: chat.clone(), bar_class: "vid-bar",
            on_close, on_code,
            code_class: "vid-open-code",
            code_title: if on_code.is_some() { "Open it in Code beside the chat" } else { "Code shows videos and sounds from a folder; this one isn't in one" },
            span { class: "vid-name truncate min-w-0 text-fg-dim", title: "{path}", "{pic.name}" }
            if let Some(c) = count { span { class: "vid-count tabular-nums shrink-0", "{c}" } }
            if let Some(d) = st.duration { span { class: "vid-duration tabular-nums shrink-0", "{clock(d)}" } }
            if let Some((w, h)) = st.size { span { class: "vid-px tabular-nums shrink-0 hidden @[420px]:inline", "{w} × {h}" } }
            if let Some(n) = bytes() { span { class: "vid-bytes tabular-nums shrink-0 hidden @[360px]:inline", "{super::widgets::size_words(n)}" } }
        }
        div { class: "vid-stage group relative flex-1 min-h-0 flex items-center justify-center p-4 outline-none",
            tabindex: "0",
            // Space is the player's here, never dictation's (the message box is covered).
            "data-takes-space": "yes",
            "aria-label": "{pic.name}: Space plays and pauses, ← → skip 5 seconds, J L 10, Shift ← → the chat's {what}, Esc closes",
            onmounted: move |e: MountedEvent| async move {
                let _ = e.set_focus(true).await;
            },
            // A click on the space around the player closes it; the player's own clicks are its controls'.
            onclick: move |_| on_close.call(()),
            onkeydown: move |e: KeyboardEvent| {
                let m = e.modifiers();
                if m.ctrl() || m.meta() || m.alt() {
                    return;
                }
                let done = match e.key() {
                    Key::Escape => { on_close.call(()); true }
                    Key::ArrowLeft if m.shift() => { if let Some(p) = prev_k.clone() { on_step.call(p); } true }
                    Key::ArrowRight if m.shift() => { if let Some(p) = next_k.clone() { on_step.call(p); } true }
                    _ => media_key(&mut player, &e, !sound),
                };
                if done {
                    e.prevent_default();
                    e.stop_propagation();
                }
            },
            if st.phase == Phase::Failed {
                CantPlay { name: pic.name.clone(), path: path.clone(), why: st.error.clone().unwrap_or_default(), on_code }
            }
            if sound {
                div { class: "relative z-10 w-full flex justify-center px-2", style: if st.phase == Phase::Failed { "display: none" } else { "" },
                    MediaPlayer { player, sound: true, name: pic.name.clone() }
                }
            } else {
                Fitted { player, class: "shadow-[0_8px_32px_rgba(0,0,0,0.5)]" }
            }
            if let Some(p) = prev_b {
                button { class: "vid-prev left-3 {side}", title: "The chat's previous video or sound (Shift ←)",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); on_step.call(p.clone()) }, "‹" }
            }
            if let Some(p) = next_b {
                button { class: "vid-next right-3 {side}", title: "The chat's next video or sound (Shift →)",
                    onclick: move |e: MouseEvent| { e.stop_propagation(); on_step.call(p.clone()) }, "›" }
            }
        }
    }
}

/// The player as large as the space around it allows, its picture's shape kept (a small video grows to
/// fit, as a player shows it); hidden until its size is known (never a frame at the wrong shape). The space
/// itself lets clicks through, so a click beside the video is the overlay's.
#[component]
fn Fitted(player: super::player::Player, #[props(default)] class: String) -> Element {
    let mut room = use_signal(|| (0.0f64, 0.0f64));
    let st = player.state();
    let (rw, rh) = room();
    let style = match st.size {
        Some((w, h)) if w > 0 && h > 0 && rw > 0.0 && rh > 0.0 => {
            let s = (rw / w as f64).min(rh / h as f64);
            format!("width: {}px; height: {}px; opacity: 1", (w as f64 * s).floor(), (h as f64 * s).floor())
        }
        // Hidden until its size is known; a failed one takes no room (its message shows instead).
        _ if st.phase == Phase::Failed => "display: none".to_owned(),
        _ => "width: 320px; height: 180px; opacity: 0".to_owned(),
    };
    rsx! {
        div { class: "vid-room absolute inset-4 flex items-center justify-center pointer-events-none",
            onmounted: move |e: MountedEvent| async move {
                if let Ok(r) = e.get_client_rect().await {
                    if *room.peek() == (0.0, 0.0) && r.width() > 0.0 {
                        room.set((r.width(), r.height()));
                    }
                }
            },
            onresize: move |e: ResizeEvent| {
                if let Ok(sz) = e.get_border_box_size() {
                    if (sz.width, sz.height) != *room.peek() {
                        room.set((sz.width, sz.height));
                    }
                }
            },
            div { class: "vid-frame pointer-events-auto", style: "{style}", onclick: move |e: MouseEvent| e.stop_propagation(),
                MediaPlayer { player, class: "{class}" }
            }
        }
    }
}

/// A video the browser can't play, said plainly, with what to do instead.
#[component]
fn CantPlay(name: String, path: String, why: String, on_code: Option<EventHandler<()>>, #[props(default)] editor: Option<EventHandler<()>>) -> Element {
    let short = name.rsplit('/').next().unwrap_or(&name).to_owned();
    rsx! {
        div { class: "vid-cant relative z-10 max-w-[460px] flex flex-col items-center gap-3 px-6 py-5 rounded-[10px] border border-line2 bg-panel text-center text-[12.5px] text-fg-dim",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            span { class: "text-muted", super::Glyph { name: "film" } }
            p { class: "text-fg", "This browser can't play {crate::safeshare::name(&path, &short, true)}." }
            p { class: "text-faint", "{why}." }
            code { class: "vid-path select-all font-mono text-[11.5px] text-fg-soft break-all", "{crate::safeshare::path(&path, true)}" }
            div { class: "flex items-center gap-2",
                if let Some(h) = on_code {
                    button { class: "vid-open-code h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |e: MouseEvent| { e.stop_propagation(); h.call(()) }, "Open in Code" }
                }
                if let Some(h) = editor {
                    button { class: "open-in-editor h-7 px-3 rounded-[7px] border border-line2 bg-card text-fg text-[12px] cursor-pointer hover:border-blue",
                        onclick: move |e: MouseEvent| { e.stop_propagation(); h.call(()) }, "Open in your editor" }
                }
            }
        }
    }
}

/// The videos a tool's output names, on its card: each opens over the chat.
#[component]
pub fn ToolVideos(paths: Vec<String>, session: String, on_intent: EventHandler<ChatIntent>) -> Element {
    let links = try_use_context::<FileLinks>();
    let found: Vec<(String, String)> = paths.iter().filter_map(|p| links.as_ref()?.lookup(&session, p)).collect();
    if found.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "tool-videos flex flex-wrap gap-1.5 pl-[42px] pr-3 pb-2.5 pt-0.5 min-w-0",
            for (rel, abs) in found {
                button { key: "{rel}", class: "tool-video inline-flex items-center gap-1.5 h-7 max-w-full px-2.5 rounded-[7px] border border-line2 bg-card text-fg-dim text-[12px] cursor-pointer hover:border-blue hover:text-fg",
                    "data-rel": "{rel}", title: "{rel} · plays over the chat",
                    onclick: {
                        let (session, rel, abs) = (session.clone(), rel.clone(), abs.clone());
                        move |e: MouseEvent| {
                            e.stop_propagation();
                            on_intent.call(ChatIntent::OpenFile { session_id: session.clone(), rel: rel.clone(), abs: abs.clone(), line: None, editor: false });
                        }
                    },
                    span { class: "text-muted flex", super::Glyph { name: "play" } }
                    span { class: "font-mono truncate", "{crate::safeshare::path(&abs, true)}" }
                }
            }
        }
    }
}

/// Code's video view, a sound's too: the player filling the pane (a sound's card in its
/// middle), its name, length, size; the player's keys.
#[component]
pub fn VideoView(path: String, url: String, rel: String, abs: String, on_intent: EventHandler<ChatIntent>) -> Element {
    let mut player = use_player();
    let sound = is_sound(&rel);
    let mut bytes = use_signal(|| None::<u64>);
    let mut opened = use_signal(String::new);
    // A changed file (its address carries its time on disk) is opened again; its time first becoming known
    // (from 0) is not a change, so a video started at once keeps playing.
    let first_time = opened.peek().strip_suffix("?v=0").is_some_and(|b| url.split("?v=").next() == Some(b));
    if first_time {
        opened.set(url.clone());
    } else if *opened.peek() != url {
        opened.set(url.clone());
        let play_url = crate::link::auth_asset_url_now(&url);
        player.open(&play_url);
        let u = url.clone();
        spawn(async move {
            if let Some(n) = super::widgets::bytes_at(&u).await {
                bytes.set(Some(n));
            }
        });
    }
    let st = player.state();
    let editor = {
        let a = abs.clone();
        EventHandler::new(move |_: ()| on_intent.call(ChatIntent::OpenInEditor { path: a.clone() }))
    };
    rsx! {
        div { class: "code-video flex-1 min-h-0 flex flex-col outline-none", tabindex: "0", "data-path": "{path}", "data-takes-space": "yes",
            "data-kind": if sound { "sound" } else { "video" },
            onkeydown: move |e: KeyboardEvent| {
                if media_key(&mut player, &e, !sound) {
                    e.prevent_default();
                    e.stop_propagation();
                }
            },
            div { class: "relative flex-1 min-h-0 flex items-center justify-center p-4 bg-code",
                if st.phase == Phase::Failed {
                    CantPlay { name: rel.clone(), path: abs.clone(), why: st.error.clone().unwrap_or_default(), on_code: None, editor: Some(editor) }
                }
                if sound {
                    div { class: "w-full flex justify-center", style: if st.phase == Phase::Failed { "display: none" } else { "" },
                        MediaPlayer { player, sound: true, name: rel.clone() }
                    }
                } else {
                    Fitted { player }
                }
            }
            div { class: "code-status h-6 shrink-0 flex items-center gap-3 px-3 border-t border-raised text-faint text-[11px] whitespace-nowrap overflow-hidden",
                span { class: "truncate min-w-0", "{crate::safeshare::name(&rel, &rel, true)}" }
                span { class: "ml-auto" }
                if let Some(d) = st.duration { span { class: "vid-duration tabular-nums", "{clock(d)}" } }
                if let Some((w, h)) = st.size { span { class: "vid-px tabular-nums", "{w} × {h}" } }
                if let Some(n) = bytes() { span { class: "vid-bytes tabular-nums", "{super::widgets::size_words(n)}" } }
            }
        }
    }
}

/// The address the Browser pane's player plays a media address from (turn 105): our own file routes as
/// they are; a web address through the Gateway Service's `/web-media`, which answers ranges even when the
/// address's server doesn't (the docs site's `http.server` answers 200 and the whole file, and the browser
/// can't seek it). `None` for an address that isn't a sound or a video.
pub fn browser_media_src(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if !is_media(path) {
        return None;
    }
    if super::browser::is_own(url) {
        return Some(url.to_owned());
    }
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then(|| format!("/web-media?url={}", String::from(js_sys::encode_uri_component(url))))
}

/// A sound or a video at an address, in the Browser pane (turn 105): the Editor's player in place of the
/// browser's own page for it, with the player's keys.
#[component]
pub fn BrowserMedia(src: String, name: String) -> Element {
    let mut player = use_player();
    let sound = is_sound(&name);
    {
        let src = src.clone();
        use_hook(move || {
            let play_src = crate::link::auth_asset_url_now(&src);
            player.open(&play_src);
        });
    }
    let st = player.state();
    rsx! {
        div { class: "browser-media relative flex-1 min-h-0 flex items-center justify-center p-4 bg-code outline-none", tabindex: "0", "data-takes-space": "yes",
            "data-kind": if sound { "sound" } else { "video" },
            "aria-label": "{name}: Space plays and pauses, ← → skip 5 seconds, J L 10",
            onmounted: move |e: MountedEvent| async move {
                let _ = e.set_focus(true).await;
            },
            onkeydown: move |e: KeyboardEvent| {
                if media_key(&mut player, &e, !sound) {
                    e.prevent_default();
                    e.stop_propagation();
                }
            },
            if st.phase == Phase::Failed {
                CantPlay { name: name.clone(), path: name.clone(), why: st.error.clone().unwrap_or_default(), on_code: None }
            }
            if sound {
                div { class: "w-full flex justify-center", style: if st.phase == Phase::Failed { "display: none" } else { "" },
                    MediaPlayer { player, sound: true, name: name.clone() }
                }
            } else {
                Fitted { player }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_are_known_by_their_extension() {
        for p in ["a.mp4", "b/c.WEBM", "d.mov", "e.mkv", "f.m4v"] {
            assert!(is_video(p), "{p}");
        }
        for p in ["a.png", "greet.py", "mp4", "x.mp4.txt", "page.html"] {
            assert!(!is_video(p), "{p}");
        }
    }

    #[test]
    fn sounds_are_known_by_their_extension() {
        for p in ["a.mp3", "b/c.WAV", "d.ogg", "e.flac", "f.m4a", "g.opus"] {
            assert!(is_sound(p) && is_media(p) && !is_video(p), "{p}");
        }
        for p in ["a.mp4", "greet.py", "mp3", "x.mp3.txt"] {
            assert!(!is_sound(p), "{p}");
        }
        assert_eq!(named_videos("hear takes/a.mp3 and see b.mp4"), vec!["takes/a.mp3", "b.mp4"]);
    }

    #[test]
    fn a_text_names_its_videos_once_each_in_its_order() {
        assert_eq!(named_videos("see vid/clip.mp4 and vid/clip.webm, then (vid/old.mov). Again vid/clip.mp4:3"), vec!["vid/clip.mp4", "vid/clip.webm", "vid/old.mov"]);
        // A command's output as the card's JSON shows it: escaped line ends end a word.
        assert_eq!(named_videos(r#"{"stdout": "frame=60\nwrote out/made.mp4\n", "file":"/w/a.mkv"}"#), vec!["out/made.mp4", "/w/a.mkv"]);
        assert!(named_videos("https://x.y/a.mp4 and 3.14 and greet.py").is_empty());
        assert_eq!(named_videos("ffmpeg -i in.mov -c:v libx264 `out/final.mp4`"), vec!["in.mov", "out/final.mp4"]);
    }
}
