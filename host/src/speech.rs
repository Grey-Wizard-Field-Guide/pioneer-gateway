//! Speech to text for the composer's dictation, through the model the person chose in Settings ›
//! Dictation ([`wire::SpeechTo`]):
//!
//! - **A model on this machine:** a folder in the layout `parakeet-rs` reads (`encoder-model.onnx`
//!   or `encoder-model.int8.onnx`, `decoder_joint-model.onnx` or `decoder_joint-model.int8.onnx`,
//!   `vocab.txt`), run by the Gateway Service's own ONNX Runtime: `ort`'s prebuilt static library,
//!   linked into this binary at build time (see Cargo.toml), so nothing is loaded from anywhere else.
//!   The model loads on the first dictation (~1 s) and unloads after 30 minutes idle by default
//!   (reloading automatically on the next dictation). While the person speaks, the audio so far is
//!   read again every ~0.7 s and the words replace the last ones; when they stop, it is read once more.
//! - **A model service:** one HTTP request when the person stops: the usual `audio/transcriptions`
//!   form (a 16 kHz WAV `file` and the `model`), the key from the environment variable the person
//!   named, sent as a bearer token; the answer's `text` is the words.
//! - **Nothing chosen:** nothing is read; the page says to choose a model.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use parakeet_rs::{ParakeetTDT, Transcriber};
use wire::{DictationInfo, SpeechTo};

pub const SAMPLE_RATE: u32 = 16_000;

/// Default idle duration before a loaded local speech model is unloaded from RAM (30 minutes).
/// Set `0` (via `PIONEER_CHAT_SPEECH_IDLE_SECS=0` or `[dictation].idle_secs = 0`) to keep loaded.
pub const DEFAULT_IDLE_SECS: u64 = 1_800;

/// The runtime a model on this machine runs on (the version `ort` 2.0.0-rc.13 downloads and links).
pub const RUNTIME: &str = "ONNX Runtime 1.28.0, inside the Gateway Service";

/// The loaded model and the folder it came from (another folder loads again).
static LOCAL: Mutex<Option<(PathBuf, Result<ParakeetTDT, String>)>> = Mutex::new(None);

/// When the loaded model last read speech.
static LAST_USE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Resolve the effective idle-unload timeout in seconds (`0` disables idle unload).
///
/// Precedence:
/// 1. `PIONEER_CHAT_SPEECH_IDLE_SECS` env var (when set to a valid unsigned integer, including `0`)
/// 2. `[dictation].idle_secs` from `~/.pioneer/config` (when set, including `0`)
/// 3. [`DEFAULT_IDLE_SECS`] (`1800` s = 30 min)
pub fn resolve_idle_secs(env: Option<&str>, config_idle_secs: Option<u64>) -> u64 {
    if let Some(secs) = env.and_then(|v| v.trim().parse::<u64>().ok()) {
        return secs;
    }
    config_idle_secs.unwrap_or(DEFAULT_IDLE_SECS)
}

/// Ask glibc on Linux to return freed heap arenas to the OS right after unloading a large ONNX model.
#[inline]
fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Drop the loaded local speech model if it has been idle for at least `secs` seconds.
/// Returns `true` if a model slot was released.
fn let_go_if_idle(secs: u64) -> bool {
    if secs == 0 {
        return false;
    }
    let idle = || LAST_USE.lock().ok().and_then(|l| *l).is_some_and(|t| t.elapsed().as_secs() >= secs);
    if !idle() {
        return false;
    }
    // Never waits on a dictation in progress: it is let go at a later look. Asked again once the
    // model is held, so a reading that ran between the two looks keeps it.
    let dropped = match LOCAL.try_lock() {
        Ok(mut g) => {
            if !idle() {
                return false;
            }
            let prev = g.take();
            if let Ok(mut l) = LAST_USE.lock() {
                *l = None;
            }
            prev
        }
        Err(_) => return false,
    };
    if dropped.is_some() {
        drop(dropped);
        trim_allocator();
        eprintln!("speech: model let go after {secs}s unused");
        return true;
    }
    false
}

/// Release a loaded local speech model after it has sat unused (`PIONEER_CHAT_SPEECH_IDLE_SECS` >
/// `[dictation].idle_secs` > `1800` s default; `0` keeps the model loaded). Reloads automatically
/// on the next dictation.
pub fn let_go_when_idle(config_idle_secs: Option<u64>) {
    let secs = resolve_idle_secs(
        std::env::var("PIONEER_CHAT_SPEECH_IDLE_SECS").ok().as_deref(),
        config_idle_secs,
    );
    if secs == 0 {
        return;
    }
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(secs.clamp(1, 5)));
        let_go_if_idle(secs);
    });
}

/// What a model folder lacks (empty: it holds a model in the layout `parakeet-rs` reads).
pub fn folder_lacks(folder: &Path) -> Vec<&'static str> {
    if !folder.is_dir() {
        return vec!["such folder"];
    }
    let names: Vec<String> = std::fs::read_dir(folder)
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let has = |pre: &str| names.iter().any(|n| n.starts_with(pre) && n.ends_with(".onnx"));
    let mut lacks = Vec::new();
    if !has("encoder-model") {
        lacks.push("encoder-model.onnx");
    }
    if !has("decoder_joint-model") {
        lacks.push("decoder_joint-model.onnx");
    }
    if !names.iter().any(|n| n == "vocab.txt") {
        lacks.push("vocab.txt");
    }
    lacks
}

/// Read a `MODEL_KEY_*` secret from `~/.pioneer/secrets` (`0600`) when not present in the process env.
pub fn read_model_key_from_secrets_file(path: &Path, key_env: &str) -> Option<String> {
    if !key_env.starts_with("MODEL_KEY_") || key_env.len() <= "MODEL_KEY_".len() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != key_env {
            continue;
        }
        let v = v.trim();
        let unquoted = if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            &v[1..v.len() - 1]
        } else {
            v
        };
        if !unquoted.is_empty() {
            return Some(unquoted.to_owned());
        }
    }
    None
}

/// Resolve a speech service bearer key: check process environment first, then fall back to
/// `~/.pioneer/secrets` for `MODEL_KEY_*` names so the Gateway service need not load all secrets into env.
fn resolve_secret_key(key_env: &str) -> Option<String> {
    let k = key_env.trim();
    if k.is_empty() {
        return None;
    }
    if let Ok(v) = std::env::var(k) {
        if !v.is_empty() {
            return Some(v);
        }
    }
    if k.starts_with("MODEL_KEY_") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            return read_model_key_from_secrets_file(&home.join(".pioneer/secrets"), k);
        }
    }
    None
}

fn speech_blocked_infra_ports() -> Vec<u16> {
    let mut ports = vec![
        crate::bootstrap::DEFAULT_PORT,
        crate::bootstrap::DEFAULT_DATALAKE_PORT,
        crate::bootstrap::DEFAULT_MEMORY_BUILDER_PORT,
        crate::bootstrap::DEFAULT_SEAWEEDFS_S3_PORT,
        crate::bootstrap::DEFAULT_SEAWEEDFS_CATALOG_PORT,
        crate::bootstrap::DEFAULT_SEAWEEDFS_ADMIN_PORT,
        crate::bootstrap::DEFAULT_MODELS_PORT,
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if let Ok(boot) = crate::bootstrap::Bootstrap::load(&home) {
            for p in [
                boot.infra_ports.gateway,
                boot.infra_ports.datalake,
                boot.infra_ports.memory_builder,
                boot.infra_ports.seaweedfs_s3,
                boot.infra_ports.seaweedfs_catalog,
                boot.infra_ports.seaweedfs_admin,
                boot.infra_ports.models,
            ] {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
        }
    }
    ports
}

/// Whether the chosen place can take speech, and what it lacks, for Settings.
pub fn info(to: &SpeechTo) -> DictationInfo {
    let (ready, note) = match to {
        SpeechTo::Nothing => (false, "nothing chosen: the microphone asks for a model here".to_owned()),
        SpeechTo::Local { folder } => {
            let lacks = folder_lacks(Path::new(folder));
            if folder.trim().is_empty() {
                (false, "no folder given".to_owned())
            } else if lacks.is_empty() {
                (true, "ready: the model loads on the first dictation".to_owned())
            } else {
                (false, format!("not a model folder: no {}", lacks.join(", no ")))
            }
        }
        SpeechTo::Service { url, key_env, .. } => {
            if url.trim().is_empty() {
                (false, "no address given".to_owned())
            } else if key_env.trim().is_empty() {
                (true, "ready: sent with no key".to_owned())
            } else if resolve_secret_key(key_env).is_some() {
                (true, format!("ready: the key is read from {}", key_env.trim()))
            } else {
                (false, format!("{} is not set in the environment or ~/.pioneer/secrets", key_env.trim()))
            }
        }
    };
    DictationInfo { runtime: RUNTIME.to_owned(), ready, note }
}

/// Whether the words are read again while the person speaks (a model on this machine), or once at
/// the end (a service: each reading is a request).
pub fn live(to: &SpeechTo) -> bool {
    matches!(to, SpeechTo::Local { .. })
}

/// The words in 16 kHz mono audio, from the chosen place.
pub async fn transcribe(to: &SpeechTo, samples: Vec<f32>) -> Result<String, String> {
    if matches!(to, SpeechTo::Nothing) {
        return Err("no dictation model chosen: choose one in Settings › Dictation".into());
    }
    if samples.len() < SAMPLE_RATE as usize / 4 {
        return Ok(String::new());
    }
    match to {
        SpeechTo::Nothing => unreachable!(),
        SpeechTo::Local { folder } => {
            let folder = PathBuf::from(folder);
            tokio::task::spawn_blocking(move || local(&folder, samples)).await.map_err(|e| e.to_string())?
        }
        SpeechTo::Service { url, model, key_env } => service(url, model, key_env, &samples).await,
    }
}

fn local(folder: &Path, samples: Vec<f32>) -> Result<String, String> {
    let mut guard = LOCAL.lock().map_err(|_| "speech model lock poisoned".to_string())?;
    if guard.as_ref().is_none_or(|(f, _)| f != folder) {
        // Release any previous model before loading a different folder so peak RAM does not double.
        if guard.take().is_some() {
            trim_allocator();
        }
        let lacks = folder_lacks(folder);
        let started = std::time::Instant::now();
        let m = if lacks.is_empty() {
            ParakeetTDT::from_pretrained(folder, None).map_err(|e| format!("loading the model in {}: {e}", folder.display()))
        } else {
            Err(format!("{} is not a model folder: no {}", folder.display(), lacks.join(", no ")))
        };
        eprintln!(
            "speech: model from {} {} in {:.1}s",
            folder.display(),
            if m.is_ok() { "loaded" } else { "not loaded" },
            started.elapsed().as_secs_f32()
        );
        *guard = Some((folder.to_path_buf(), m));
    }
    let out = match guard.as_mut().map(|(_, m)| m) {
        Some(Ok(m)) => m
            .transcribe_samples(samples, SAMPLE_RATE, 1, None)
            .map(|r| r.text.trim().to_owned())
            .map_err(|e| e.to_string()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("no model".into()),
    };
    if let Ok(mut l) = LAST_USE.lock() {
        *l = Some(std::time::Instant::now());
    }
    out
}

/// 16 kHz mono samples as a 16-bit PCM WAV file.
pub fn wav(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes());
    }
    out
}

async fn service(url: &str, model: &str, key_env: &str, samples: &[f32]) -> Result<String, String> {
    let key_env = key_env.trim();
    let key = if key_env.is_empty() {
        None
    } else {
        Some(
            resolve_secret_key(key_env)
                .ok_or_else(|| format!("{key_env} is not set in the environment or ~/.pioneer/secrets"))?,
        )
    };
    let policy = crate::net_guard::NetPolicy {
        allow_loopback_ports: Vec::new(),
        allow_any_user_loopback: true,
        blocked_loopback_ports: speech_blocked_infra_ports(),
        max_redirects: 0,
    };
    let (parsed, addrs) = crate::net_guard::resolve_and_validate(url.trim(), &policy)
        .await
        .map_err(|e| format!("the model service address was refused: {e}"))?;
    let client = crate::net_guard::build_pinned_client(
        &parsed.host,
        &addrs,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(10),
        None,
    )?;
    let part = reqwest::multipart::Part::bytes(wav(samples))
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new().part("file", part).text("model", model.to_owned());
    let mut req = client.post(parsed.url.clone()).multipart(form);
    if let Some(k) = key {
        req = req.bearer_auth(k);
    }
    let resp = req.send().await.map_err(|e| format!("the model service did not answer: {e}"))?;
    let status = resp.status();
    if status.is_redirection() {
        return Err("the model service attempted a redirect, which is not allowed".into());
    }
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        return Err(format!("the model service said {status}: {}", text.chars().take(200).collect::<String>()));
    }
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| format!("the model service's answer is not JSON: {e}"))?;
    v.get("text")
        .and_then(|t| t.as_str())
        .map(|t| t.trim().to_owned())
        .ok_or_else(|| "the model service's answer has no text".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A stand-in service on a free port: answers one request with `answer`, hands back what it got.
    async fn standin(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/audio/transcriptions", l.local_addr().unwrap());
        let h = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 65536];
            loop {
                let n = s.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let len = text[..head_end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if got.len() >= head_end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let body = answer.as_bytes();
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            s.write_all(head.as_bytes()).await.unwrap();
            s.write_all(body).await.unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        (url, h)
    }

    #[tokio::test]
    async fn a_model_service_gets_a_wav_the_model_and_the_key_from_its_variable() {
        let (url, h) = standin(r#"{"text":" hello there "}"#).await;
        // SAFETY: only this test reads this variable.
        unsafe { std::env::set_var("MODEL_KEY_SPEECH_TEST_A", "sk-test-123") };
        let to = SpeechTo::Service { url, model: "stt-model".into(), key_env: "MODEL_KEY_SPEECH_TEST_A".into() };
        assert!(info(&to).ready);
        let words = transcribe(&to, vec![0.1; SAMPLE_RATE as usize]).await.unwrap();
        assert_eq!(words, "hello there");
        let got = h.await.unwrap();
        assert!(got.starts_with("POST /v1/audio/transcriptions"), "{}", &got[..80]);
        assert!(got.to_ascii_lowercase().contains("authorization: bearer sk-test-123"));
        assert!(got.contains("name=\"model\"\r\n\r\nstt-model"));
        assert!(got.contains("RIFF") && got.contains("WAVEfmt "));
        assert!(!live(&to));
    }

    #[tokio::test]
    async fn speech_service_reads_model_key_from_secrets_file_and_blocks_ssrf_and_redirects() {
        let dir = std::env::temp_dir().join(format!("speech-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sec = dir.join("secrets");
        std::fs::write(&sec, "# comment\nS3_SECRET_KEY=nope\nexport MODEL_KEY_DICT=\"sk-from-file\"\n").unwrap();
        assert_eq!(read_model_key_from_secrets_file(&sec, "MODEL_KEY_DICT").as_deref(), Some("sk-from-file"));
        assert_eq!(read_model_key_from_secrets_file(&sec, "S3_SECRET_KEY"), None);
        let _ = std::fs::remove_dir_all(&dir);

        // Cloud metadata & protected Pioneer infra ports must be refused before connecting.
        for bad in ["http://169.254.169.254/latest/meta-data", "http://127.0.0.1:8700/v1/audio/transcriptions"] {
            let to = SpeechTo::Service { url: bad.into(), model: "m".into(), key_env: String::new() };
            let err = transcribe(&to, vec![0.1; SAMPLE_RATE as usize]).await.unwrap_err();
            assert!(err.contains("refused"), "expected SSRF refusal for {bad}, got: {err}");
        }
    }

    #[tokio::test]
    async fn a_service_whose_key_variable_is_not_set_says_so_and_sends_nothing() {
        let to = SpeechTo::Service { url: "http://127.0.0.1:9/x".into(), model: "m".into(), key_env: "MODEL_KEY_SPEECH_TEST_UNSET".into() };
        let e = transcribe(&to, vec![0.0; SAMPLE_RATE as usize]).await.unwrap_err();
        assert!(e.contains("MODEL_KEY_SPEECH_TEST_UNSET is not set"), "{e}");
        assert!(!info(&to).ready);
    }

    #[tokio::test]
    async fn nothing_chosen_and_a_folder_without_a_model_say_what_is_missing() {
        let e = transcribe(&SpeechTo::Nothing, vec![0.0; SAMPLE_RATE as usize]).await.unwrap_err();
        assert!(e.contains("Settings › Dictation"), "{e}");
        let dir = std::env::temp_dir().join(format!("speech-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let to = SpeechTo::Local { folder: dir.display().to_string() };
        let i = info(&to);
        assert!(!i.ready && i.note.contains("vocab.txt") && i.runtime.contains("ONNX Runtime"), "{i:?}");
        let e = transcribe(&to, vec![0.0; SAMPLE_RATE as usize]).await.unwrap_err();
        assert!(e.contains("not a model folder"), "{e}");
        assert!(live(&to));
        for f in ["encoder-model.onnx", "decoder_joint-model.onnx", "vocab.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert!(info(&to).ready);
        let _ = std::fs::remove_dir_all(&dir);

        // INT8 quantized Parakeet-TDT layout is also recognized as ready.
        let dir_int8 = std::env::temp_dir().join(format!("speech-int8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_int8);
        std::fs::create_dir_all(&dir_int8).unwrap();
        let to_int8 = SpeechTo::Local { folder: dir_int8.display().to_string() };
        for f in ["encoder-model.int8.onnx", "decoder_joint-model.int8.onnx", "vocab.txt"] {
            std::fs::write(dir_int8.join(f), "x").unwrap();
        }
        assert!(info(&to_int8).ready, "int8 model layout must be ready");
        let _ = std::fs::remove_dir_all(&dir_int8);
    }

    #[test]
    fn idle_timeout_precedence_defaults_to_1800_and_supports_zero_disable() {
        assert_eq!(resolve_idle_secs(None, None), 1_800);
        assert_eq!(resolve_idle_secs(Some(""), None), 1_800);
        assert_eq!(resolve_idle_secs(Some("not-a-number"), Some(600)), 600);
        assert_eq!(resolve_idle_secs(None, Some(600)), 600);
        assert_eq!(resolve_idle_secs(None, Some(0)), 0);
        assert_eq!(resolve_idle_secs(Some("45"), Some(600)), 45);
        assert_eq!(resolve_idle_secs(Some("0"), Some(600)), 0);
        assert_eq!(resolve_idle_secs(Some(" 120 "), None), 120);
    }

    #[test]
    fn idle_unload_releases_loaded_slot_and_allows_clean_reload() {
        // Seed a synthetic entry and backdate LAST_USE past the threshold; verify let_go_if_idle clears it.
        {
            let mut g = LOCAL.lock().unwrap();
            *g = Some((PathBuf::from("/tmp/fake-speech-idle-slot"), Err("synthetic".into())));
            let mut l = LAST_USE.lock().unwrap();
            *l = Some(std::time::Instant::now() - std::time::Duration::from_secs(10));
        }
        assert!(!let_go_if_idle(0), "0 disables idle unload");
        assert!(LOCAL.lock().unwrap().is_some());
        assert!(!let_go_if_idle(60), "must not unload before threshold");
        assert!(LOCAL.lock().unwrap().is_some());
        assert!(let_go_if_idle(5), "must unload once idle >= threshold");
        assert!(LOCAL.lock().unwrap().is_none());
        assert!(LAST_USE.lock().unwrap().is_none());
        assert!(!let_go_if_idle(5), "second call when already empty is a no-op");
    }

    #[test]
    fn the_wav_is_16_khz_mono_16_bit() {
        let w = wav(&[0.0, 1.0, -1.0]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u16::from_le_bytes(w[22..24].try_into().unwrap()), 1);
        assert_eq!(w.len(), 44 + 6);
    }

    /// Dictation reaches its model only through the setting: no source file of the Gateway Service
    /// loads a runtime or a model from another program's folder, or names one (the carry-over of
    /// one machine's Voxtype folder was removed for the 0.1.0 release).
    #[test]
    fn no_path_into_another_programs_runtime_or_model() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![dir.join("main.rs"), dir.join("server.rs")];
        files.extend(std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rs")));
        let mut hits = Vec::new();
        for p in files {
            let all = std::fs::read_to_string(&p).unwrap().to_lowercase();
            // The code, not its own tests (this one names what it looks for).
            let text = all.split("#[cfg(test)]").next().unwrap_or("");
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            for bad in ["onnxruntime/capi", "libonnxruntime", "site-packages", "init_from(", "load-dynamic", "voxtype"] {
                if text.contains(bad) {
                    hits.push(format!("{name}: {bad}"));
                }
            }
            if name == "speech.rs" && text.contains("harness-acp") {
                hits.push(format!("{name}: harness-acp"));
            }
        }
        assert!(hits.is_empty(), "{hits:?}");
        let cargo = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
        assert!(!cargo.contains("load-dynamic") && cargo.contains("download-binaries"), "the runtime is linked in, not loaded from a file");
    }
}
