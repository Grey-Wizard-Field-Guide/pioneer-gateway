//! Sounds and videos at a web address, for the Editor's player: `GET /web-media?url=<address>`.
//!
//! A media element seeks only when its server answers byte ranges. Some simple HTTP servers (such as
//! Python's `http.server`) answer every request 200 with the whole file and no `Accept-Ranges`, causing
//! Chromium to mark the media unseekable (`seekable` [0, 0]). The Editor's player asks for such an
//! address here instead:
//!
//! - The request's `Range` goes on to the address. A 206 comes back as it is (the bytes streamed through,
//!   its `Content-Range`), so a server that answers ranges is only passed through.
//! - A 200 (the range ignored): the whole file is kept once in `<state>/web-media/` (named by a digest of
//!   the address), and the range is answered from it as any served file is ([`crate::server::stream_file`]:
//!   206, `Content-Range`, `Accept-Ranges`, 416 past the end). The copy is used again while the address's
//!   answer has the same length and `Last-Modified`; a changed file is kept anew. The folder is emptied at
//!   every start.
//! - Only `http`/`https` addresses whose path names a sound or a video (by its extension); anything else
//!   400. A server that can't be reached 502.
//! - Only for the Editor's own page: the request carries a valid short-lived read-only asset token
//!   (`?at=<asset_token>`), so another site's page can't make the Gateway Service fetch addresses.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use axum::{
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};

/// The route.
pub const PATH: &str = "/web-media";

/// The sounds the Editor plays (Chromium plays these).
pub const SOUND_EXTS: [&str; 9] = ["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", "weba"];
/// The videos the Editor plays.
pub const VIDEO_EXTS: [&str; 5] = ["mp4", "webm", "mov", "mkv", "m4v"];

/// The extension of an address's path (its query and fragment aside), lower case.
fn ext_of(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or(path);
    last.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// A web address of a sound or a video, and its type.
pub fn media_type(url: &str) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let e = ext_of(url);
    if !(SOUND_EXTS.contains(&e.as_str()) || VIDEO_EXTS.contains(&e.as_str())) {
        return None;
    }
    Some(crate::files::content_type(std::path::Path::new(&format!("x.{e}"))))
}

/// Maximum bytes allowed for any single fetched media file (100 MiB).
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum total bytes kept across `<state>/web-media/` before oldest-first eviction (512 MiB).
pub const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;

/// One fetch at a time per address while its copy is made.
fn lock_for(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = std::sync::OnceLock::new();
    LOCKS.get_or_init(Default::default).lock().unwrap().entry(key.to_owned()).or_default().clone()
}

/// The folder the copies are kept in; emptied at every start.
pub fn dir(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join("web-media")
}

pub fn clear(state_dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir(state_dir));
}

fn refused(code: StatusCode, why: &'static str) -> Response {
    (
        code,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, crate::guard::STRICT_SANDBOX_CSP),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        why,
    )
        .into_response()
}

/// Verify upstream `Content-Type` is strictly `audio/*` or `video/*` (rejects HTML/JSON/text).
pub fn is_allowed_media_content_type(ct: Option<&str>) -> bool {
    let Some(raw) = ct else { return false };
    let mime = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime.starts_with("audio/") || mime.starts_with("video/")
}

/// Evict oldest cached media files in `folder` until total disk usage is at most `quota_bytes`.
pub fn evict_cache_quota(folder: &std::path::Path, quota_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut items: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e == "meta" || e == "part") {
            continue;
        }
        let Ok(meta) = ent.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        items.push((mtime, len, path));
    }
    if total <= quota_bytes {
        return;
    }
    items.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, path) in items {
        if total <= quota_bytes {
            break;
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("meta"));
        total = total.saturating_sub(len);
    }
}

/// `GET /web-media?url=…&at=…` (see the module).
/// Requires a dedicated purpose-scoped media token, rejects `Origin: null`, validates every DNS/IP
/// and redirect hop (max 3) via [`crate::net_guard`], verifies `audio/*` or `video/*` Content-Type,
/// and enforces `100 MiB` per-file / `512 MiB` total cache caps.
pub async fn serve(
    state_dir: PathBuf,
    allowed: bool,
    allowed_local_ports: Vec<u16>,
    method: Method,
    headers: HeaderMap,
    url: Option<String>,
) -> Response {
    if !allowed {
        return refused(StatusCode::FORBIDDEN, "only the Editor's own page");
    }
    // Reject opaque-origin (`Origin: null`) requests even if a token were somehow present.
    if headers
        .get_all(header::ORIGIN)
        .iter()
        .any(|v| v.to_str().map(|s| s.trim().eq_ignore_ascii_case("null")).unwrap_or(true))
    {
        return refused(StatusCode::FORBIDDEN, "opaque origin is not allowed on /web-media");
    }
    let Some(url) = url else { return refused(StatusCode::BAD_REQUEST, "no address") };
    let Some(kind) = media_type(&url) else { return refused(StatusCode::BAD_REQUEST, "not a sound or a video at a web address") };

    let policy = crate::net_guard::NetPolicy {
        allow_loopback_ports: allowed_local_ports,
        allow_any_user_loopback: false,
        allow_private_network: false,
        blocked_loopback_ports: Vec::new(),
        max_redirects: 3,
    };
    let range_str = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut extra_headers: Vec<(&str, &str)> = Vec::new();
    if let Some(ref r) = range_str {
        extra_headers.push(("range", r.as_str()));
    }
    let res = match crate::net_guard::get_following_redirects(
        &url,
        &policy,
        &extra_headers,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(10),
        None,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("web-media: {url} blocked or unreachable: {e}");
            if e.starts_with("blocked ") || e.starts_with("unsupported URL") || e.starts_with("invalid URL") {
                return refused(StatusCode::FORBIDDEN, "address blocked by SSRF policy");
            }
            return refused(StatusCode::BAD_GATEWAY, "the address could not be reached");
        }
    };
    let status = res.status().as_u16();
    let get = |h: &str| res.headers().get(h).and_then(|v| v.to_str().ok()).map(str::to_owned);
    if matches!(status, 200 | 206) {
        if !is_allowed_media_content_type(get("content-type").as_deref()) {
            return refused(StatusCode::UNSUPPORTED_MEDIA_TYPE, "upstream response is not audio or video");
        }
        if let Some(cl) = get("content-length").and_then(|v| v.parse::<u64>().ok()) {
            if cl > MAX_FILE_BYTES {
                return refused(StatusCode::PAYLOAD_TOO_LARGE, "media file exceeds 100 MiB limit");
            }
        }
    }
    match status {
        // Its server answers ranges: passed through (bounded to MAX_FILE_BYTES).
        206 if range_str.is_some() => {
            let mut out = Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_TYPE, kind)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::CONTENT_SECURITY_POLICY, crate::guard::STRICT_SANDBOX_CSP)
                .header(header::REFERRER_POLICY, "no-referrer")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
            for h in ["content-range", "content-length"] {
                if let Some(v) = get(h) {
                    out = out.header(h, v);
                }
            }
            let body = if method == Method::HEAD {
                axum::body::Body::empty()
            } else {
                axum::body::Body::from_stream(futures::stream::unfold((res, 0u64), |(mut r, mut seen)| async move {
                    match r.chunk().await {
                        Ok(Some(b)) => {
                            seen = seen.saturating_add(b.len() as u64);
                            if seen > MAX_FILE_BYTES {
                                return Some((Err(std::io::Error::other("media stream exceeded 100 MiB limit")), (r, seen)));
                            }
                            Some((Ok::<_, std::io::Error>(b), (r, seen)))
                        }
                        Ok(None) => None,
                        Err(e) => Some((Err(std::io::Error::other(e)), (r, seen))),
                    }
                }))
            };
            out.body(body).unwrap_or_else(|_| refused(StatusCode::BAD_GATEWAY, "bad answer"))
        }
        // The range ignored (or none asked): kept whole once (capped at 100 MiB / 512 MiB quota), answered from the copy.
        200 | 206 => {
            let key = hex(&Sha256::digest(url.as_bytes()));
            let folder = dir(&state_dir);
            let (file, meta) = (folder.join(&key), folder.join(format!("{key}.meta")));
            let stamp = format!("{}\n{}\n{}", url, get("content-length").unwrap_or_default(), get("last-modified").unwrap_or_default());
            let lock = lock_for(&key);
            let _held = lock.lock().await;
            let fresh = status == 200 && tokio::fs::read_to_string(&meta).await.is_ok_and(|m| m == stamp) && file.exists();
            if !fresh {
                if status != 200 {
                    return refused(StatusCode::BAD_GATEWAY, "the server answered a part unasked");
                }
                match keep(res, &folder, &file, &meta, &stamp).await {
                    Ok(()) => evict_cache_quota(&folder, MAX_CACHE_BYTES),
                    Err(e) if e.contains("limit") => {
                        return refused(StatusCode::PAYLOAD_TOO_LARGE, "media file exceeds 100 MiB limit");
                    }
                    Err(e) => {
                        eprintln!("web-media: {url} not kept: {e}");
                        return refused(StatusCode::BAD_GATEWAY, "the file could not be read from its address");
                    }
                }
            }
            crate::server::stream_file_with_csp(&file, kind, &method, &headers, crate::guard::STRICT_SANDBOX_CSP).await
        }
        416 => {
            let mut out = Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE).header(header::CACHE_CONTROL, "no-store");
            if let Some(v) = get("content-range") {
                out = out.header(header::CONTENT_RANGE, v);
            }
            out.body(axum::body::Body::empty()).unwrap_or_else(|_| refused(StatusCode::BAD_GATEWAY, "bad answer"))
        }
        s => {
            let code = StatusCode::from_u16(s).ok().filter(|c| c.is_client_error() || c.is_server_error()).unwrap_or(StatusCode::BAD_GATEWAY);
            refused(code, "the address answered with an error")
        }
    }
}

/// The whole answer into the copy (written beside it first, then renamed, so a half copy is never used).
/// Enforces [`MAX_FILE_BYTES`] while streaming and removes any partial file on overflow.
async fn keep(mut res: reqwest::Response, folder: &std::path::Path, file: &std::path::Path, meta: &std::path::Path, stamp: &str) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    tokio::fs::create_dir_all(folder).await.map_err(|e| e.to_string())?;
    let part = file.with_extension("part");
    let mut f = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
    let mut written: u64 = 0;
    while let Some(b) = res.chunk().await.map_err(|e| e.to_string())? {
        written = written.saturating_add(b.len() as u64);
        if written > MAX_FILE_BYTES {
            drop(f);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(format!("media file exceeded {MAX_FILE_BYTES} byte limit"));
        }
        f.write_all(&b).await.map_err(|e| e.to_string())?;
    }
    f.flush().await.map_err(|e| e.to_string())?;
    drop(f);
    tokio::fs::rename(&part, file).await.map_err(|e| e.to_string())?;
    tokio::fs::write(meta, stamp).await.map_err(|e| e.to_string())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sounds_and_videos_at_web_addresses() {
        assert_eq!(media_type("http://localhost:9099/assets/audio/v5/a.mp3"), Some("audio/mpeg"));
        assert_eq!(media_type("https://x.y/v/b.MP4?t=3#x"), Some("video/mp4"));
        assert_eq!(media_type("http://x.y/c.wav"), Some("audio/wav"));
        assert_eq!(media_type("file:///etc/a.mp3"), None);
        assert_eq!(media_type("http://x.y/notes.txt"), None);
        assert_eq!(media_type("http://x.y/a.mp3/"), None);
        assert_eq!(media_type("/folder-files/k/a.mp3"), None);
        assert!(is_allowed_media_content_type(Some("audio/mpeg")));
        assert!(is_allowed_media_content_type(Some("video/mp4; codecs=avc1")));
        assert!(!is_allowed_media_content_type(Some("text/html; charset=utf-8")));
        assert!(!is_allowed_media_content_type(Some("application/json")));
        assert!(!is_allowed_media_content_type(None));
    }

    #[tokio::test]
    async fn web_media_blocks_origin_null_ssrf_and_html_content_type_and_evicts_quota() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let state = std::env::temp_dir().join(format!("webmedia-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);

        // 1. Origin: null is always rejected (403).
        let mut hdrs = HeaderMap::new();
        hdrs.insert(header::ORIGIN, "null".parse().unwrap());
        let r_null = serve(state.clone(), true, vec![], Method::GET, hdrs, Some("http://127.0.0.1:9999/a.mp3".into())).await;
        assert_eq!(r_null.status(), StatusCode::FORBIDDEN);

        // 2. Unregistered loopback port is blocked by SSRF guard (403).
        let r_ssrf = serve(state.clone(), true, vec![], Method::GET, HeaderMap::new(), Some("http://127.0.0.1:8700/a.mp3".into())).await;
        assert_eq!(r_ssrf.status(), StatusCode::FORBIDDEN);

        // 3. Allowed local project port serving HTML instead of audio/video is rejected (415).
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 10\r\nConnection: close\r\n\r\n<h1>hi</h1>").await;
            }
        });
        let r_html = serve(state.clone(), true, vec![port], Method::GET, HeaderMap::new(), Some(format!("http://127.0.0.1:{port}/a.mp3"))).await;
        assert_eq!(r_html.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let _ = srv.await;

        // 4. Cache quota eviction removes oldest files first.
        let cache = dir(&state);
        std::fs::create_dir_all(&cache).unwrap();
        let f1 = cache.join("a1");
        let f2 = cache.join("a2");
        std::fs::write(&f1, vec![0u8; 64]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f2, vec![0u8; 64]).unwrap();
        evict_cache_quota(&cache, 80);
        assert!(!f1.exists() && f2.exists(), "oldest cached file must be evicted first");

        let _ = std::fs::remove_dir_all(&state);
    }
}
