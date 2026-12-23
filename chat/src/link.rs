//! The standalone page's connection to the host: same-origin single-use WebSocket tickets,
//! short-lived read-only asset/media tokens, and the one WebSocket stream.
//!
//! Used only by the mount (`main.rs`) for connection lifecycle; components only read the reactive
//! read-only asset token via [`auth_asset_url`] / [`auth_asset_url_now`].

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use dioxus::prelude::{GlobalSignal, ReadableExt, Signal};
use futures::channel::mpsc::UnboundedSender;
use serde::Deserialize;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{CloseEvent, Event, MessageEvent, RequestInit, Response, WebSocket};
use wire::{HostToPage, PageToHost, WS_PATH};

/// Reactive short-lived read-only asset token for subresource URLs (`/files/t/...`, `/folder-files/t/...`,
/// `/images/...`, `/visualize/...`, `/lab/t/...`).
pub static ASSET_TOKEN: GlobalSignal<String> = Signal::global(String::new);

/// Dedicated short-lived media token used ONLY for `/web-media` (never handed to `/files/*` previews).
pub static MEDIA_TOKEN: GlobalSignal<String> = Signal::global(String::new);

thread_local! {
    static LIVE_ASSET_TOKEN: RefCell<String> = const { RefCell::new(String::new()) };
    static LIVE_MEDIA_TOKEN: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_tokens(asset_tok: String, media_tok: String) {
    LIVE_ASSET_TOKEN.with(|slot| *slot.borrow_mut() = asset_tok.clone());
    *ASSET_TOKEN.write() = asset_tok;
    LIVE_MEDIA_TOKEN.with(|slot| *slot.borrow_mut() = media_tok.clone());
    *MEDIA_TOKEN.write() = media_tok;
}

/// Apply read-only tokens to a Gateway-served subresource URL, preserving `#fragment`:
/// - `/files/<rest>` -> `/files/t/<asset_token>/<rest>`
/// - `/folder-files/<rest>` -> `/folder-files/t/<asset_token>/<rest>`
/// - `/lab/<rest>` -> `/lab/t/<asset_token>/<rest>`
/// - `/images/...`, `/visualize/...` -> appends `?at=<asset_token>` or `&at=<asset_token>`
/// - `/web-media...` -> appends `?at=<media_token>` or `&at=<media_token>` (dedicated purpose-scoped token)
/// External URLs (`http://`, `https://`, `data:`, `blob:`) are returned untouched.
pub fn apply_subresource_tokens(url: &str, asset_token: &str, media_token: &str) -> String {
    let (base, frag) = match url.split_once('#') {
        Some((b, f)) => (b, format!("#{f}")),
        None => (url, String::new()),
    };
    if base == "/web-media" || base.starts_with("/web-media?") {
        if media_token.is_empty() {
            return url.to_owned();
        }
        let cleaned = strip_query_param(base, "at");
        let sep = if cleaned.contains('?') { '&' } else { '?' };
        return format!("{cleaned}{sep}at={media_token}{frag}");
    }
    if asset_token.is_empty() {
        return url.to_owned();
    }
    for prefix in ["/files/", "/folder-files/", "/lab/"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            let trimmed = if let Some(after_t) = rest.strip_prefix("t/") {
                after_t.split_once('/').map(|(_, r)| r).unwrap_or(rest)
            } else {
                rest
            };
            return format!("{prefix}t/{asset_token}/{trimmed}{frag}");
        }
    }
    let query_route = base.starts_with("/images/") || base.starts_with("/visualize/");
    if query_route {
        let cleaned = strip_query_param(base, "at");
        let sep = if cleaned.contains('?') { '&' } else { '?' };
        return format!("{cleaned}{sep}at={asset_token}{frag}");
    }
    url.to_owned()
}

/// Backwards-compatible single-token helper (for unit tests and non-media routes).
pub fn apply_asset_token(url: &str, token: &str) -> String {
    apply_subresource_tokens(url, token, token)
}

fn strip_query_param(base: &str, key: &str) -> String {
    let Some((path, q)) = base.split_once('?') else {
        return base.to_owned();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split_once('=').map(|(k, _)| k).unwrap_or(pair) != key)
        .collect();
    if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
}

/// Reactive subresource URL builder for Dioxus RSX components (re-renders automatically on token refresh).
pub fn auth_asset_url(url: &str) -> String {
    let at = ASSET_TOKEN.read();
    let mt = MEDIA_TOKEN.read();
    apply_subresource_tokens(url, &at, &mt)
}

/// Non-reactive subresource URL builder for event handlers, `fetch()`, `window.open()`, and media players.
pub fn auth_asset_url_now(url: &str) -> String {
    LIVE_ASSET_TOKEN.with(|a| LIVE_MEDIA_TOKEN.with(|m| apply_subresource_tokens(url, &a.borrow(), &m.borrow())))
}

/// Extract an `open=<token>` parameter from `search` (`?open=...`) or `hash` (`#open=...`),
/// returning `(token, cleaned_search, cleaned_hash)` while preserving other query parameters.
pub fn extract_open_token(search: &str, hash: &str) -> (Option<String>, String, String) {
    let mut found: Option<String> = None;
    let cleaned_search = if let Some(q) = search.strip_prefix('?') {
        let mut kept = Vec::new();
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=')
                && k == "open"
            {
                if found.is_none() && !v.is_empty() {
                    found = Some(v.to_owned());
                }
                continue;
            }
            kept.push(pair);
        }
        if kept.is_empty() {
            String::new()
        } else {
            format!("?{}", kept.join("&"))
        }
    } else {
        search.to_owned()
    };

    let cleaned_hash = if let Some(h) = hash.strip_prefix('#') {
        if let Some(v) = h.strip_prefix("open=") {
            if found.is_none() && !v.is_empty() {
                found = Some(v.split('&').next().unwrap_or(v).to_owned());
            }
            String::new()
        } else {
            hash.to_owned()
        }
    } else {
        hash.to_owned()
    };

    (found, cleaned_search, cleaned_hash)
}

/// What arrives from the socket, in order.
#[derive(Debug, Clone)]
pub enum LinkEvent {
    /// The socket is open; `again`: not the first time (the page connected again on its own).
    Open { address: String, again: bool },
    Message(HostToPage),
    /// A frame that did not parse; carried so the page can show it, never dropped silently.
    BadFrame(String),
    Closed { reason: String },
}

/// This browser window's id: kept in `sessionStorage`, so it is the same after a reload of the tab
/// and its own in every other tab.
pub fn window_id() -> String {
    const KEY: &str = "agent-chat.window";
    let store = web_sys::window().and_then(|w| w.session_storage().ok().flatten());
    if let Some(id) = store.as_ref().and_then(|s| s.get_item(KEY).ok().flatten()) {
        return id;
    }
    let id = format!("win-{:x}-{:x}", js_sys::Date::now() as u64, (js_sys::Math::random() * 4294967296.0) as u64);
    if let Some(s) = store {
        let _ = s.set_item(KEY, &id);
    }
    id
}

/// The longest wait between two tries to reach the host again.
const RETRY_MAX_MS: u32 = 10_000;
/// Silent read-only asset token refresh cadence (2 minutes; tokens live 5 minutes).
const ASSET_REFRESH_MS: u32 = 120_000;

/// The connection: one socket at a time, opened again on its own when it closes (the Gateway restarted,
/// or the network blinked), with a growing wait between tries. The page is never reloaded for it, unless
/// the host now serves a different build of the page.
pub struct HostLink {
    inner: Rc<Inner>,
}

struct Inner {
    ws: RefCell<Option<WebSocket>>,
    events: UnboundedSender<LinkEvent>,
    browser_window: String,
    address: String,
    /// Tries since the socket was last open.
    tries: Cell<u32>,
    /// Whether a socket has been open before (a later open is a reconnect).
    was_open: Cell<bool>,
    /// Whether the periodic asset-token refresh loop has already been spawned.
    refresh_started: Cell<bool>,
    /// The current socket's handlers, dropped with it.
    handlers: RefCell<Vec<Box<dyn std::any::Any>>>,
}

/// The script this page was loaded with (`/./assets/chat-<hash>.js`): a page served with another is a
/// different build.
fn own_script() -> Option<String> {
    web_sys::window()?.document()?.query_selector("script[type='module'][src]").ok().flatten()?.get_attribute("src")
}

/// Wait `ms` milliseconds.
async fn sleep(ms: u32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms as i32);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(p).await;
}

#[derive(Deserialize)]
struct WsTicketResponse {
    ticket: String,
    asset_token: String,
    #[serde(default)]
    media_token: String,
    render_mark: String,
    script: Option<String>,
}

#[derive(Deserialize)]
struct AssetTokenResponse {
    asset_token: String,
    #[serde(default)]
    media_token: String,
}

async fn post_ws_ticket() -> Option<WsTicketResponse> {
    let w = web_sys::window()?;
    let init = RequestInit::new();
    init.set_method("POST");
    let r: Response = wasm_bindgen_futures::JsFuture::from(w.fetch_with_str_and_init("/auth/ws-ticket", &init))
        .await
        .ok()?
        .dyn_into()
        .ok()?;
    if !r.ok() {
        return None;
    }
    let text = wasm_bindgen_futures::JsFuture::from(r.text().ok()?).await.ok()?.as_string()?;
    serde_json::from_str(&text).ok()
}

async fn post_asset_token() -> Option<(String, String)> {
    let w = web_sys::window()?;
    let init = RequestInit::new();
    init.set_method("POST");
    let r: Response = wasm_bindgen_futures::JsFuture::from(w.fetch_with_str_and_init("/auth/asset-token", &init))
        .await
        .ok()?
        .dyn_into()
        .ok()?;
    if !r.ok() {
        return None;
    }
    let text = wasm_bindgen_futures::JsFuture::from(r.text().ok()?).await.ok()?.as_string()?;
    serde_json::from_str::<AssetTokenResponse>(&text).ok().map(|a| (a.asset_token, a.media_token))
}

impl Inner {
    fn start_asset_refresh(self: &Rc<Self>) {
        if self.refresh_started.replace(true) {
            return;
        }
        wasm_bindgen_futures::spawn_local(async move {
            loop {
                sleep(ASSET_REFRESH_MS).await;
                if let Some((fresh_asset, fresh_media)) = post_asset_token().await {
                    set_tokens(fresh_asset, fresh_media);
                }
            }
        });
    }

    fn open(self: &Rc<Self>, mark: &str, ticket: &str) -> Result<(), String> {
        // `wss` when the page came over https (a front proxy serving it under an allowed host).
        let scheme = if web_sys::window().and_then(|w| w.location().protocol().ok()).as_deref() == Some("https:") { "wss" } else { "ws" };
        let ws = WebSocket::new(&format!(
            "{scheme}://{}{WS_PATH}?window={}&render={mark}&ticket={ticket}",
            self.address, self.browser_window
        ))
        .map_err(|e| format!("{e:?}"))?;

        let (tx, me) = (self.events.clone(), Rc::downgrade(self));
        let on_open = Closure::<dyn FnMut(Event)>::new(move |_| {
            let Some(me) = me.upgrade() else { return };
            me.tries.set(0);
            let again = me.was_open.replace(true);
            let _ = tx.unbounded_send(LinkEvent::Open { address: me.address.clone(), again });
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let tx = self.events.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            if let Some(text) = e.data().as_string() {
                let ev = match HostToPage::from_frame(&text) {
                    Ok(m) => LinkEvent::Message(m),
                    Err(err) => LinkEvent::BadFrame(err.0),
                };
                let _ = tx.unbounded_send(ev);
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let (tx, me) = (self.events.clone(), Rc::downgrade(self));
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |e: CloseEvent| {
            let reason = if e.reason().is_empty() { format!("code {}", e.code()) } else { e.reason() };
            let _ = tx.unbounded_send(LinkEvent::Closed { reason: format!("{reason}; connecting again") });
            if let Some(me) = me.upgrade() {
                me.ws.borrow_mut().take();
                me.again();
            }
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        *self.handlers.borrow_mut() = vec![Box::new(on_open), Box::new(on_message), Box::new(on_close)];
        *self.ws.borrow_mut() = Some(ws);
        Ok(())
    }

    async fn connect_now(self: &Rc<Self>, check_upgrade: bool) {
        match post_ws_ticket().await {
            Some(resp) => {
                if check_upgrade
                    && let (Some(cur), Some(latest)) = (own_script(), resp.script.as_deref())
                    && cur != latest
                {
                    if let Some(w) = web_sys::window() {
                        let _ = w.location().reload();
                    }
                    return;
                }
                set_tokens(resp.asset_token, resp.media_token);
                self.start_asset_refresh();
                if self.open(&resp.render_mark, &resp.ticket).is_err() {
                    self.again();
                }
            }
            None => {
                self.again();
            }
        }
    }

    /// Try again after a wait that doubles each time (0.5 s, 1 s, 2 s … at most 10 s): mint a fresh
    /// single-use WS ticket + asset token + render mark over same-origin `POST /auth/ws-ticket`.
    fn again(self: &Rc<Self>) {
        let me = self.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let n = me.tries.get();
            me.tries.set(n + 1);
            sleep((500u32 << n.min(5)).min(RETRY_MAX_MS)).await;
            me.connect_now(true).await;
        });
    }
}

impl HostLink {
    /// Silently strip any legacy `?open=` / `#open=` bookmark param, mint a same-origin single-use
    /// WS ticket via `POST /auth/ws-ticket`, and stream events into `events`.
    pub fn connect(events: UnboundedSender<LinkEvent>, browser_window: &str) -> Result<Self, String> {
        let window = web_sys::window().ok_or("no window")?;
        let loc = window.location();
        let address = loc.host().map_err(|e| format!("{e:?}"))?;

        let pathname = loc.pathname().unwrap_or_else(|_| "/".to_owned());
        let search = loc.search().unwrap_or_default();
        let hash = loc.hash().unwrap_or_default();
        let (open_tok, clean_search, clean_hash) = extract_open_token(&search, &hash);
        if open_tok.is_some()
            && let Ok(history) = window.history()
        {
            let clean_url = format!("{pathname}{clean_search}{clean_hash}");
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&clean_url));
        }

        let inner = Rc::new(Inner {
            ws: RefCell::new(None),
            events,
            browser_window: browser_window.to_owned(),
            address,
            tries: Cell::new(0),
            was_open: Cell::new(false),
            refresh_started: Cell::new(false),
            handlers: RefCell::new(vec![]),
        });

        let me = inner.clone();
        wasm_bindgen_futures::spawn_local(async move {
            me.connect_now(false).await;
        });

        Ok(Self { inner })
    }

    /// Whether the socket is open (a send on a closed one is dropped, not logged as an error).
    pub fn is_open(&self) -> bool {
        self.inner.ws.borrow().as_ref().is_some_and(|ws| ws.ready_state() == WebSocket::OPEN)
    }

    pub fn send(&self, msg: &PageToHost) {
        if self.is_open() {
            if let Some(ws) = self.inner.ws.borrow().as_ref() {
                let _ = ws.send_with_str(&msg.to_frame());
            }
        }
    }

    /// Dictation audio: one binary frame of 16 kHz mono f32 little-endian samples.
    pub fn send_audio(&self, samples: &[f32]) {
        if !self.is_open() {
            return;
        }
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        if let Some(ws) = self.inner.ws.borrow().as_ref() {
            let _ = ws.send_with_u8_array(&bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_asset_token_prefixes_files_folders_labs_and_queries_images_vis_media() {
        let tok = "v1.1800000000.abcdef";
        assert_eq!(apply_asset_token("/files/s1/docs/index.html#sec", tok), format!("/files/t/{tok}/s1/docs/index.html#sec"));
        assert_eq!(apply_asset_token("/files/t/old/s1/docs/index.html", tok), format!("/files/t/{tok}/s1/docs/index.html"));
        assert_eq!(apply_asset_token("/folder-files/2f77/docs/page.html?ss=w1", tok), format!("/folder-files/t/{tok}/2f77/docs/page.html?ss=w1"));
        assert_eq!(apply_asset_token("/lab/alpha/index.html", tok), format!("/lab/t/{tok}/alpha/index.html"));
        assert_eq!(apply_asset_token("/images/s1/abc.png", tok), format!("/images/s1/abc.png?at={tok}"));
        assert_eq!(apply_asset_token("/visualize/s1?p=a.html&t=Chart", tok), format!("/visualize/s1?p=a.html&t=Chart&at={tok}"));
        assert_eq!(apply_asset_token("/visualize/s1?p=a.html&t=Chart&at=old", tok), format!("/visualize/s1?p=a.html&t=Chart&at={tok}"));
        assert_eq!(apply_asset_token("/web-media?url=http%3A%2F%2F127.0.0.1%3A99%2Fa.mp4", tok), format!("/web-media?url=http%3A%2F%2F127.0.0.1%3A99%2Fa.mp4&at={tok}"));
        assert_eq!(apply_asset_token("https://example.com/a.png", tok), "https://example.com/a.png");
        assert_eq!(apply_asset_token("data:image/png;base64,AA", tok), "data:image/png;base64,AA");
        assert_eq!(apply_asset_token("/files/s1/a.html", ""), "/files/s1/a.html");
    }

    #[test]
    fn extract_open_token_strips_open_param_and_preserves_other_query_params() {
        assert_eq!(extract_open_token("?open=abc123", ""), (Some("abc123".into()), String::new(), String::new()));
        assert_eq!(extract_open_token("?window=w1&open=abc123&x=1", "#top"), (Some("abc123".into()), "?window=w1&x=1".into(), "#top".into()));
        assert_eq!(extract_open_token("", "#open=def456"), (Some("def456".into()), String::new(), String::new()));
        assert_eq!(extract_open_token("?window=w1", ""), (None, "?window=w1".into(), String::new()));
    }
}
