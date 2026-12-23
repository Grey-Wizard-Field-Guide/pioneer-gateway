//! The microphone, for dictation: opened only when the person acts (push-to-talk shortcut, holding
//! Space, or the microphone button), read as 16 kHz mono samples through the browser's audio API
//! from Rust (`web-sys`), and sent to the host as binary frames. The words come back as
//! `host/dictation`.
//!
//! Under `dictation-fast-start` (
//!
//! - One reusable 16 kHz `AudioContext` stays **`suspended` with ZERO connected `MediaStream` and
//!   ZERO live tracks** between clips (0% mic access at rest).
//! - `getUserMedia` (raw mono: echoCancellation/noiseSuppression/autoGainControl disabled) runs in
//!   parallel with `ctx.resume()`, feeding an off-main-thread `AudioWorkletNode` emitting 512-sample
//!   (32 ms) mono chunks with zero speaker loopback (falls back to `ScriptProcessorNode(1024)` if
//!   `AudioWorklet` is unavailable).
//! - **Zero hot-mic cooldown (non-negotiable):** `stop_tracks_now()` calls `MediaStreamTrack.stop()`
//!   synchronously FIRST on every release, `Escape`, `blur`, or brief tap abort.
//! - Generation-guarded `ctx.suspend()` ensures a late flush from clip `g - 1` can NEVER suspend
//!   clip `g`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use futures::channel::mpsc::UnboundedSender;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AudioContext, AudioContextOptions, AudioContextState, AudioProcessingEvent, AudioWorkletNode,
    AudioWorkletNodeOptions, Blob, BlobPropertyBag, GainNode, MediaStream,
    MediaStreamAudioSourceNode, MediaStreamConstraints, MessageEvent, ScriptProcessorNode, Url,
};

use crate::link::HostLink;

/// Level sample emitted on every real audio chunk for a specific dictation generation.
#[derive(Debug, Clone, Copy)]
pub struct LevelFrame {
    pub generation: u32,
    pub level: f32,
}

/// Legacy microphone path (used verbatim when `dictation-fast-start` is OFF).
pub struct Mic {
    ctx: AudioContext,
    stream: MediaStream,
    _on_audio: Closure<dyn FnMut(AudioProcessingEvent)>,
    node: ScriptProcessorNode,
}

impl Mic {
    /// Open the microphone and stream its audio to the host; levels (0–1) go to `levels`.
    pub async fn open(link: Rc<HostLink>, generation: u32, levels: UnboundedSender<LevelFrame>) -> Result<Mic, String> {
        let window = web_sys::window().ok_or("no window")?;
        let devices = window.navigator().media_devices().map_err(|e| format!("{e:?}"))?;
        let c = MediaStreamConstraints::new();
        c.set_audio(&JsValue::TRUE);
        let promise = devices.get_user_media_with_constraints(&c).map_err(|e| format!("{e:?}"))?;
        let stream: MediaStream = JsFuture::from(promise)
            .await
            .map_err(|e| format!("the microphone was not opened: {}", e.as_string().unwrap_or_else(|| format!("{e:?}"))))?
            .dyn_into()
            .map_err(|_| "not a media stream")?;
        let opts = AudioContextOptions::new();
        opts.set_sample_rate(16_000.0);
        let ctx = AudioContext::new_with_context_options(&opts).map_err(|e| format!("{e:?}"))?;
        let source = ctx.create_media_stream_source(&stream).map_err(|e| format!("{e:?}"))?;
        let node = ctx
            .create_script_processor_with_buffer_size_and_number_of_input_channels_and_number_of_output_channels(4096, 1, 1)
            .map_err(|e| format!("{e:?}"))?;
        let on_audio = Closure::<dyn FnMut(AudioProcessingEvent)>::new(move |e: AudioProcessingEvent| {
            let Ok(buf) = e.input_buffer() else { return };
            let Ok(samples) = buf.get_channel_data(0) else { return };
            link.send_audio(&samples);
            let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
            let _ = levels.unbounded_send(LevelFrame { generation, level: (rms * 8.0).min(1.0) });
        });
        node.set_onaudioprocess(Some(on_audio.as_ref().unchecked_ref()));
        source.connect_with_audio_node(&node).map_err(|e| format!("{e:?}"))?;
        node.connect_with_audio_node(&ctx.destination()).map_err(|e| format!("{e:?}"))?;
        Ok(Mic { ctx, stream, _on_audio: on_audio, node })
    }

    pub fn close(self) {
        self.node.set_onaudioprocess(None);
        let _ = self.node.disconnect();
        stop_stream_tracks(&self.stream);
        let _ = self.ctx.close();
    }
}

/// Synchronously stops every `MediaStreamTrack` on `stream` (0 ms PipeWire close, zero hot mic).
pub fn stop_stream_tracks(stream: &MediaStream) {
    for t in stream.get_tracks().iter() {
        if let Ok(t) = t.dyn_into::<web_sys::MediaStreamTrack>() {
            t.stop();
        }
    }
}

/// Inline AudioWorkletProcessor emitting 512-sample (32 ms @ 16 kHz) mono `Float32Array` chunks
/// off the main thread. Never copies mic samples into `outputs` (zero speaker loopback).
const WORKLET_JS: &str = r#"
class PioneerDictationProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._buf = new Float32Array(512);
    this._pos = 0;
    this._stopped = false;
    this.port.onmessage = (ev) => {
      if (ev.data === 'flush') {
        if (this._pos > 0) {
          const out = this._buf.slice(0, this._pos);
          this._pos = 0;
          this.port.postMessage(out, [out.buffer]);
        }
        this._stopped = true;
      }
    };
  }
  process(inputs, outputs) {
    if (this._stopped) return false;
    const ch = inputs[0] && inputs[0][0];
    if (ch) {
      let i = 0;
      while (i < ch.length) {
        const take = Math.min(ch.length - i, 512 - this._pos);
        this._buf.set(ch.subarray(i, i + take), this._pos);
        this._pos += take;
        i += take;
        if (this._pos === 512) {
          const out = this._buf;
          this._buf = new Float32Array(512);
          this._pos = 0;
          this.port.postMessage(out, [out.buffer]);
        }
      }
    }
    return true;
  }
}
registerProcessor('pioneer-dictation-processor', PioneerDictationProcessor);
"#;

/// Reusable suspended `AudioContext` engine for `dictation-fast-start`.
/// Holds ZERO `MediaStream`s and ZERO tracks at rest.
#[derive(Default)]
pub struct FastMicEngine {
    ctx: Option<AudioContext>,
    worklet_ready: bool,
    worklet_failed: bool,
    pub active_gen: u64,
}

impl FastMicEngine {
    pub fn bump_gen(&mut self) -> u64 {
        self.active_gen += 1;
        self.active_gen
    }

    /// Ensure the single reusable 16 kHz `AudioContext` exists (created lazily on first use).
    fn ensure_ctx(&mut self) -> Result<AudioContext, String> {
        if let Some(ctx) = &self.ctx {
            if ctx.state() != AudioContextState::Closed {
                return Ok(ctx.clone());
            }
            self.ctx = None;
            self.worklet_ready = false;
        }
        let opts = AudioContextOptions::new();
        opts.set_sample_rate(16_000.0);
        let ctx = AudioContext::new_with_context_options(&opts).map_err(|e| format!("{e:?}"))?;
        self.ctx = Some(ctx.clone());
        self.worklet_ready = false;
        Ok(ctx)
    }

    /// Generation-guarded `ctx.suspend()`: ONLY suspends if no newer clip has started since `my_gen`.
    pub fn suspend_if_current(&self, my_gen: u64) {
        if self.active_gen != my_gen {
            return;
        }
        if let Some(ctx) = &self.ctx {
            if ctx.state() == AudioContextState::Running {
                let _ = ctx.suspend();
            }
        }
    }
}

enum FastNode {
    Worklet {
        node: AudioWorkletNode,
        _on_msg: Closure<dyn FnMut(MessageEvent)>,
    },
    ScriptFallback {
        node: ScriptProcessorNode,
        _on_audio: Closure<dyn FnMut(AudioProcessingEvent)>,
    },
}

/// Active fast-start microphone session.
pub struct FastMic {
    pub generation: u32,
    pub engine_gen: u64,
    stream: MediaStream,
    source: MediaStreamAudioSourceNode,
    silent_gain: GainNode,
    node: FastNode,
    alive: Rc<Cell<bool>>,
}

/// Handle returned by [`FastMic::begin_stop_flush`] AFTER all `MediaStreamTrack`s have ALREADY been
/// synchronously stopped. Holds the worklet port briefly (~25 ms) to drain the final partial `< 512`
/// sample tail before sending `DictationStop`, or is cancelled synchronously if a back-to-back
/// `StartDictation` arrives first.
pub struct PendingStopFlush {
    pub generation: u32,
    pub engine_gen: u64,
    pub token: u64,
    source: MediaStreamAudioSourceNode,
    silent_gain: GainNode,
    node: FastNode,
    alive: Rc<Cell<bool>>,
}

impl PendingStopFlush {
    /// Synchronously detach audio callbacks, disconnect nodes, and conditionally suspend the
    /// reusable `AudioContext` (only if `engine.active_gen == self.engine_gen`).
    pub fn finish(self, engine: &FastMicEngine) {
        self.alive.set(false);
        detach_nodes(&self.source, &self.silent_gain, &self.node);
        engine.suspend_if_current(self.engine_gen);
    }
}

fn detach_nodes(source: &MediaStreamAudioSourceNode, silent_gain: &GainNode, node: &FastNode) {
    match node {
        FastNode::Worklet { node, .. } => {
            if let Ok(port) = node.port() {
                port.set_onmessage(None);
                port.close();
            }
            let _ = node.disconnect();
        }
        FastNode::ScriptFallback { node, .. } => {
            node.set_onaudioprocess(None);
            let _ = node.disconnect();
        }
    }
    let _ = source.disconnect();
    let _ = silent_gain.disconnect();
}

/// Whether a `getUserMedia` error from raw mono audio constraints should retry with plain
/// `{ audio: true }`. Never retries on permission denial (avoids re-prompting) or genuine
/// missing-device errors (`NotFoundError` / `DevicesNotFoundError`).
pub fn should_retry_plain_audio(err: &str) -> bool {
    !(err.contains("NotAllowed")
        || err.contains("PermissionDenied")
        || err.contains("NotFound")
        || err.contains("DevicesNotFound"))
}

/// User-facing dictation open error message, preserving the active shortcut label (never
/// hardcoding `"hold Space"` when a configured push-to-talk hotkey is active) and distinguishing
/// blocked permissions from missing/busy microphones.
pub fn format_open_error(err: &str, hotkey_label: &str) -> String {
    if err.contains("NotAllowed") || err.contains("PermissionDenied") {
        let retry = hotkey_label.trim();
        if retry.is_empty() {
            "Microphone is blocked for this page. Allow it in the address bar's site settings, then try again.".into()
        } else {
            format!(
                "Microphone is blocked for this page. Allow it in the address bar's site settings, then try {retry} again."
            )
        }
    } else if err.contains("NotFound") || err.contains("DevicesNotFound") {
        "No microphone found. Check that a microphone is connected and enabled in your browser or system sound settings.".into()
    } else if err.contains("NotSupported") || err.contains("NotReadable") {
        "Could not open the microphone — another app may be using it or the browser could not access it.".into()
    } else {
        err.to_owned()
    }
}

fn raw_mono_audio_constraints() -> MediaStreamConstraints {
    let c = MediaStreamConstraints::new();
    let audio = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&audio, &JsValue::from_str("echoCancellation"), &JsValue::FALSE);
    let _ = js_sys::Reflect::set(&audio, &JsValue::from_str("noiseSuppression"), &JsValue::FALSE);
    let _ = js_sys::Reflect::set(&audio, &JsValue::from_str("autoGainControl"), &JsValue::FALSE);
    let _ = js_sys::Reflect::set(&audio, &JsValue::from_str("channelCount"), &JsValue::from_f64(1.0));
    c.set_audio(&audio.into());
    c
}

async fn ensure_worklet_loaded(ctx: &AudioContext, engine: &Rc<RefCell<FastMicEngine>>) -> bool {
    {
        let e = engine.borrow();
        if e.worklet_ready {
            return true;
        }
        if e.worklet_failed {
            return false;
        }
    }
    let Ok(worklet) = ctx.audio_worklet() else {
        engine.borrow_mut().worklet_failed = true;
        return false;
    };
    let parts = js_sys::Array::of1(&JsValue::from_str(WORKLET_JS));
    let bag = BlobPropertyBag::new();
    bag.set_type("application/javascript");
    let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag) else {
        engine.borrow_mut().worklet_failed = true;
        return false;
    };
    let Ok(url) = Url::create_object_url_with_blob(&blob) else {
        engine.borrow_mut().worklet_failed = true;
        return false;
    };
    let res = match worklet.add_module(&url) {
        Ok(promise) => JsFuture::from(promise).await.is_ok(),
        Err(_) => false,
    };
    let _ = Url::revoke_object_url(&url);
    let mut e = engine.borrow_mut();
    if res {
        e.worklet_ready = true;
    } else {
        e.worklet_failed = true;
    }
    res
}

impl FastMic {
    /// Open raw mono mic in parallel with resuming the reusable suspended `AudioContext` and
    /// loading the inline `AudioWorklet` module once per page.
    pub async fn open(
        engine: Rc<RefCell<FastMicEngine>>,
        engine_gen: u64,
        generation: u32,
        link: Rc<HostLink>,
        levels: UnboundedSender<LevelFrame>,
    ) -> Result<FastMic, String> {
        let window = web_sys::window().ok_or("no window")?;
        let devices = window.navigator().media_devices().map_err(|e| format!("{e:?}"))?;
        let ctx = engine.borrow_mut().ensure_ctx()?;

        // Launch raw mono `getUserMedia` in parallel with `ctx.resume()` + one-time worklet load.
        let gum_fut = async {
            let c = raw_mono_audio_constraints();
            let first = match devices.get_user_media_with_constraints(&c) {
                Ok(p) => JsFuture::from(p).await,
                Err(e) => Err(e),
            };
            let stream_val = match first {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("{e:?}");
                    if should_retry_plain_audio(&msg) {
                        let fallback = MediaStreamConstraints::new();
                        fallback.set_audio(&JsValue::TRUE);
                        let p = devices.get_user_media_with_constraints(&fallback).map_err(|e| format!("{e:?}"))?;
                        JsFuture::from(p)
                            .await
                            .map_err(|e| format!("the microphone was not opened: {}", e.as_string().unwrap_or_else(|| format!("{e:?}"))))?
                    } else {
                        return Err(format!("the microphone was not opened: {}", e.as_string().unwrap_or(msg)));
                    }
                }
            };
            stream_val.dyn_into::<MediaStream>().map_err(|_| "not a media stream".to_owned())
        };

        let ctx_fut = async {
            if let Ok(p) = ctx.resume() {
                let _ = JsFuture::from(p).await;
            }
            ensure_worklet_loaded(&ctx, &engine).await
        };

        let (stream_res, worklet_ok) = futures::future::join(gum_fut, ctx_fut).await;
        let stream = stream_res?;

        // If a newer stop/start already superseded `engine_gen` while awaiting, stop tracks
        // synchronously right now (zero hot mic) and return immediately.
        if engine.borrow().active_gen != engine_gen {
            stop_stream_tracks(&stream);
            return Err("superseded".into());
        }

        let source = ctx.create_media_stream_source(&stream).map_err(|e| {
            stop_stream_tracks(&stream);
            format!("{e:?}")
        })?;
        let silent_gain = ctx.create_gain().map_err(|e| {
            stop_stream_tracks(&stream);
            format!("{e:?}")
        })?;
        // Gain = 0.0 guarantees zero speaker loopback even if downstream destination is attached.
        silent_gain.gain().set_value(0.0);

        let alive = Rc::new(Cell::new(true));
        let node = if worklet_ok {
            let opts = AudioWorkletNodeOptions::new();
            opts.set_number_of_inputs(1);
            opts.set_number_of_outputs(1);
            opts.set_channel_count(1);
            match AudioWorkletNode::new_with_options(&ctx, "pioneer-dictation-processor", &opts) {
                Ok(wnode) => {
                    let port = wnode.port().map_err(|e| {
                        stop_stream_tracks(&stream);
                        format!("{e:?}")
                    })?;
                    let alive_cb = alive.clone();
                    let link_cb = link.clone();
                    let levels_cb = levels.clone();
                    let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
                        if !alive_cb.get() {
                            return;
                        }
                        if let Ok(arr) = ev.data().dyn_into::<js_sys::Float32Array>() {
                            let len = arr.length() as usize;
                            if len == 0 {
                                return;
                            }
                            let mut samples = vec![0.0f32; len];
                            arr.copy_to(&mut samples);
                            link_cb.send_audio(&samples);
                            let rms = (samples.iter().map(|s| s * s).sum::<f32>() / len as f32).sqrt();
                            let _ = levels_cb.unbounded_send(LevelFrame { generation, level: (rms * 8.0).min(1.0) });
                        }
                    });
                    port.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
                    source.connect_with_audio_node(&wnode).map_err(|e| {
                        stop_stream_tracks(&stream);
                        format!("{e:?}")
                    })?;
                    wnode.connect_with_audio_node(&silent_gain).map_err(|e| {
                        stop_stream_tracks(&stream);
                        format!("{e:?}")
                    })?;
                    silent_gain.connect_with_audio_node(&ctx.destination()).map_err(|e| {
                        stop_stream_tracks(&stream);
                        format!("{e:?}")
                    })?;
                    FastNode::Worklet { node: wnode, _on_msg: on_msg }
                }
                Err(_) => {
                    build_script_fallback(&ctx, &stream, &source, &silent_gain, alive.clone(), generation, link, levels)?
                }
            }
        } else {
            build_script_fallback(&ctx, &stream, &source, &silent_gain, alive.clone(), generation, link, levels)?
        };

        Ok(FastMic { generation, engine_gen, stream, source, silent_gain, node, alive })
    }

    /// Synchronously stop every `MediaStreamTrack` FIRST, then request a final `< 512`-sample flush
    /// from the worklet. Zero hot-mic cooldown.
    pub fn begin_stop_flush(self, token: u64) -> PendingStopFlush {
        stop_stream_tracks(&self.stream);
        if let FastNode::Worklet { node, .. } = &self.node {
            if let Ok(port) = node.port() {
                let _ = port.post_message(&JsValue::from_str("flush"));
            }
        }
        PendingStopFlush {
            generation: self.generation,
            engine_gen: self.engine_gen,
            token,
            source: self.source,
            silent_gain: self.silent_gain,
            node: self.node,
            alive: self.alive,
        }
    }

    /// Synchronously stop every `MediaStreamTrack` FIRST, detach callbacks, disconnect nodes, and
    /// suspend the reusable `AudioContext` if no newer clip has started.
    pub fn close_immediate(self, engine: &FastMicEngine) {
        stop_stream_tracks(&self.stream);
        self.alive.set(false);
        detach_nodes(&self.source, &self.silent_gain, &self.node);
        engine.suspend_if_current(self.engine_gen);
    }
}

fn build_script_fallback(
    ctx: &AudioContext,
    stream: &MediaStream,
    source: &MediaStreamAudioSourceNode,
    silent_gain: &GainNode,
    alive: Rc<Cell<bool>>,
    generation: u32,
    link: Rc<HostLink>,
    levels: UnboundedSender<LevelFrame>,
) -> Result<FastNode, String> {
    let node = ctx
        .create_script_processor_with_buffer_size_and_number_of_input_channels_and_number_of_output_channels(1024, 1, 1)
        .map_err(|e| {
            stop_stream_tracks(stream);
            format!("{e:?}")
        })?;
    let on_audio = Closure::<dyn FnMut(AudioProcessingEvent)>::new(move |e: AudioProcessingEvent| {
        if !alive.get() {
            return;
        }
        let Ok(buf) = e.input_buffer() else { return };
        let Ok(samples) = buf.get_channel_data(0) else { return };
        link.send_audio(&samples);
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
        let _ = levels.unbounded_send(LevelFrame { generation, level: (rms * 8.0).min(1.0) });
        if let Ok(out) = e.output_buffer() {
            if let Ok(mut ch) = out.get_channel_data(0) {
                ch.fill(0.0);
                let _ = out.copy_to_channel(&ch, 0);
            }
        }
    });
    node.set_onaudioprocess(Some(on_audio.as_ref().unchecked_ref()));
    source.connect_with_audio_node(&node).map_err(|e| {
        stop_stream_tracks(stream);
        format!("{e:?}")
    })?;
    node.connect_with_audio_node(silent_gain).map_err(|e| {
        stop_stream_tracks(stream);
        format!("{e:?}")
    })?;
    silent_gain.connect_with_audio_node(&ctx.destination()).map_err(|e| {
        stop_stream_tracks(stream);
        format!("{e:?}")
    })?;
    Ok(FastNode::ScriptFallback { node, _on_audio: on_audio })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_audio_retry_skips_permission_and_missing_mic() {
        assert!(!should_retry_plain_audio("NotAllowedError: Permission denied"));
        assert!(!should_retry_plain_audio("PermissionDeniedError"));
        assert!(!should_retry_plain_audio("NotFoundError: Requested device not found"));
        assert!(!should_retry_plain_audio("DevicesNotFoundError"));
        assert!(should_retry_plain_audio("OverconstrainedError: channelCount"));
        assert!(should_retry_plain_audio("NotReadableError: Could not start audio source"));
        assert!(should_retry_plain_audio("AbortError: Starting audioinput failed"));
        assert!(should_retry_plain_audio("TypeError: Failed to execute getUserMedia"));
    }

    #[test]
    fn format_open_error_uses_active_hotkey_and_separates_causes() {
        let blocked = format_open_error("NotAllowedError: Permission denied", "Ctrl + Space");
        assert!(blocked.contains("Ctrl + Space"), "{blocked}");
        assert!(!blocked.contains("hold Space"), "{blocked}");
        assert!(blocked.contains("site settings"), "{blocked}");

        let blocked_empty = format_open_error("PermissionDeniedError", "");
        assert!(blocked_empty.contains("try again"), "{blocked_empty}");

        let missing = format_open_error("NotFoundError: Requested device not found", "Ctrl + Space");
        assert!(missing.contains("No microphone found"), "{missing}");

        let busy = format_open_error("NotReadableError: Device in use", "Ctrl + Space");
        assert!(busy.contains("Could not open the microphone"), "{busy}");
    }
}
