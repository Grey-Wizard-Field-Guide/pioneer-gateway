//! Copy any same-origin or local raster image shown in chat, markdown pages, or the picture
//! viewer directly to the system clipboard as normalized `image/png` pixels.
//!
//! Security & Privacy Mode invariants:
//! - Only same-origin relative paths (`/...`, never `//...`), same-origin `http(s):` / `blob:`
//!   URLs, and explicit raster `data:image/{png,jpeg,webp,gif};` URLs are allowed. Cross-origin
//!   URLs and active content (`javascript:`, `data:image/svg+xml`, `data:text/html`) are rejected.
//! - Fetch uses `credentials: "same-origin"` and `redirect: "error"`, enforces a 32 MiB byte cap,
//!   and verifies `Content-Type` starts with `image/`.
//! - Images are rasterized through an offscreen `<canvas>` (`toBlob("image/png")`), guaranteeing
//!   Chromium/Wayland `image/png` clipboard compatibility and stripping EXIF / file-path metadata
//!   in the normal rasterized path (no paths, URLs, or alt text are copied).
//! - `new ClipboardItem({ "image/png": pngBlobPromise })` is handed synchronously to
//!   `navigator.clipboard.write(...)` inside the user click / `Ctrl+C` event so user activation
//!   remains valid across async fetch and canvas conversion.

use dioxus::prelude::*;

/// Maximum image payload accepted for clipboard copy (32 MiB).
#[cfg(target_arch = "wasm32")]
const MAX_IMAGE_COPY_BYTES: usize = 32 * 1024 * 1024;
/// Maximum canvas edge length when rasterizing to PNG.
#[cfg(target_arch = "wasm32")]
const MAX_CANVAS_DIM: u32 = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CopyStatus {
    #[default]
    Idle,
    Copying,
    Copied,
    Failed(String),
}

impl CopyStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Copy",
            Self::Copying => "Copying…",
            Self::Copied => "Copied",
            Self::Failed(_) => "Copy failed",
        }
    }

    pub fn is_copied(&self) -> bool {
        matches!(self, Self::Copied)
    }

    pub fn failed_reason(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
}

/// Extract `scheme://authority` (lowercase) from an `http://` or `https://` URL.
fn extract_http_origin(url: &str) -> Option<String> {
    let rest = if let Some(r) = url.strip_prefix("http://") {
        ("http://", r)
    } else if let Some(r) = url.strip_prefix("https://") {
        ("https://", r)
    } else {
        return None;
    };
    let authority = rest.1.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{}{}", rest.0, authority.to_ascii_lowercase()))
}

/// Validate that `raw` is a safe local/same-origin image URL suitable for clipboard pixel copy.
/// Returns the trimmed URL on success or a plain-English refusal reason on error.
pub fn allowed_copy_image_url(raw: &str, page_origin: Option<&str>) -> Result<String, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("No image URL available to copy");
    }
    // Reject backslashes and ASCII control characters upfront so URL-parser tricks like `/\host/x`
    // or `/\t/host/x` (which browsers normalize to protocol-relative `//host/x`) can never pass.
    if s.bytes().any(|b| b == b'\\' || b <= 0x1F || b == 0x7F) {
        return Err("External images cannot be copied directly");
    }
    if s.starts_with('/') {
        if s.starts_with("//") {
            return Err("External images cannot be copied directly");
        }
        return Ok(s.to_owned());
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("data:") {
        if lower.starts_with("data:image/png;")
            || lower.starts_with("data:image/jpeg;")
            || lower.starts_with("data:image/jpg;")
            || lower.starts_with("data:image/webp;")
            || lower.starts_with("data:image/gif;")
        {
            return Ok(s.to_owned());
        }
        return Err("This image format cannot be copied directly");
    }
    if let Some(after_blob) = s.strip_prefix("blob:") {
        let Some(page_orig) = page_origin.and_then(extract_http_origin) else {
            return Err("Only same-origin images can be copied");
        };
        let Some(blob_orig) = extract_http_origin(after_blob) else {
            return Err("Only same-origin images can be copied");
        };
        if blob_orig == page_orig {
            return Ok(s.to_owned());
        }
        return Err("External images cannot be copied directly");
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let Some(page_orig) = page_origin.and_then(extract_http_origin) else {
            return Err("External images cannot be copied directly");
        };
        let Some(url_orig) = extract_http_origin(s) else {
            return Err("External images cannot be copied directly");
        };
        if url_orig == page_orig {
            return Ok(s.to_owned());
        }
        return Err("External images cannot be copied directly");
    }
    Err("External images cannot be copied directly")
}

/// Begin copying an image URL to the system clipboard as `image/png` and update `status`.
/// On WASM, initiates `navigator.clipboard.write([new ClipboardItem({"image/png": promise})])`
/// synchronously during the calling click/keydown gesture before yielding to async resolution.
#[cfg(target_arch = "wasm32")]
pub fn trigger_copy_image(raw_url: String, mut status: Signal<CopyStatus>) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::{JsFuture, future_to_promise};

    let Some(win) = web_sys::window() else {
        if let Ok(mut w) = status.try_write() {
            *w = CopyStatus::Failed("Clipboard unavailable".into());
        }
        return;
    };
    let page_origin = win.location().origin().ok();
    let validated = match allowed_copy_image_url(&raw_url, page_origin.as_deref()) {
        Ok(u) => {
            // Defense in depth: resolve relative/http URLs via browser URL parser and verify exact same-origin.
            if !u.to_ascii_lowercase().starts_with("data:") && !u.starts_with("blob:") {
                if let Some(orig) = page_origin.as_deref() {
                    let same = web_sys::Url::new_with_base(&u, orig)
                        .ok()
                        .is_some_and(|resolved| resolved.origin() == orig);
                    if !same {
                        set_transient_failure(status, "External images cannot be copied directly".to_owned());
                        return;
                    }
                }
            }
            crate::link::auth_asset_url_now(&u)
        }
        Err(msg) => {
            set_transient_failure(status, msg.to_owned());
            return;
        }
    };

    let clipboard = win.navigator().clipboard();
    let write_fn = js_sys::Reflect::get(&clipboard, &wasm_bindgen::JsValue::from_str("write"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok());
    let ci_ctor = js_sys::Reflect::get(&win, &wasm_bindgen::JsValue::from_str("ClipboardItem"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok());
    let (Some(write_fn), Some(ci_ctor)) = (write_fn, ci_ctor) else {
        set_transient_failure(status, "Clipboard image copy is not available in this browser".into());
        return;
    };

    if let Ok(mut w) = status.try_write() {
        *w = CopyStatus::Copying;
    }

    // Produce the PNG Blob inside a Promise handed synchronously to ClipboardItem so Chromium /
    // Wayland keeps the user gesture active during fetch + canvas rasterization.
    let blob_promise = future_to_promise(async move {
        fetch_and_normalize_png(&validated)
            .await
            .map(wasm_bindgen::JsValue::from)
            .map_err(|e| wasm_bindgen::JsValue::from_str(&e))
    });

    let map = js_sys::Object::new();
    if js_sys::Reflect::set(&map, &wasm_bindgen::JsValue::from_str("image/png"), &blob_promise).is_err() {
        set_transient_failure(status, "Could not prepare clipboard image".into());
        return;
    }
    let ci_args = js_sys::Array::of1(&map);
    let item = match js_sys::Reflect::construct(&ci_ctor, &ci_args) {
        Ok(v) => v,
        Err(_) => {
            set_transient_failure(status, "Browser refused clipboard image item".into());
            return;
        }
    };
    let items = js_sys::Array::of1(&item);
    let write_promise = match write_fn.call1(&clipboard, &items) {
        Ok(p) => match p.dyn_into::<js_sys::Promise>() {
            Ok(pr) => pr,
            Err(_) => {
                set_transient_failure(status, "Clipboard write did not return a promise".into());
                return;
            }
        },
        Err(_) => {
            set_transient_failure(status, "Clipboard permission denied".into());
            return;
        }
    };

    wasm_bindgen_futures::spawn_local(async move {
        match JsFuture::from(write_promise).await {
            Ok(_) => {
                if let Ok(mut w) = status.try_write() {
                    *w = CopyStatus::Copied;
                }
                crate::clock::sleep_ms(1600).await;
                let still_copied = status
                    .try_read()
                    .is_ok_and(|r| *r == CopyStatus::Copied);
                if still_copied {
                    if let Ok(mut w) = status.try_write() {
                        *w = CopyStatus::Idle;
                    }
                }
            }
            Err(err) => {
                let reason = err
                    .as_string()
                    .or_else(|| {
                        js_sys::Reflect::get(&err, &wasm_bindgen::JsValue::from_str("message"))
                            .ok()
                            .and_then(|v| v.as_string())
                    })
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Clipboard copy failed".to_owned());
                set_transient_failure(status, reason);
            }
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub fn trigger_copy_image(raw_url: String, mut status: Signal<CopyStatus>) {
    match allowed_copy_image_url(&raw_url, None) {
        Ok(_) => status.set(CopyStatus::Copied),
        Err(e) => status.set(CopyStatus::Failed(e.to_owned())),
    }
}

#[cfg(target_arch = "wasm32")]
fn set_transient_failure(mut status: Signal<CopyStatus>, msg: String) {
    let target = CopyStatus::Failed(msg);
    if let Ok(mut w) = status.try_write() {
        *w = target.clone();
    }
    wasm_bindgen_futures::spawn_local(async move {
        crate::clock::sleep_ms(2400).await;
        let still_same = status
            .try_read()
            .is_ok_and(|r| *r == target);
        if still_same {
            if let Ok(mut w) = status.try_write() {
                *w = CopyStatus::Idle;
            }
        }
    });
}

/// Fetch the validated same-origin / local image and rasterize to a clean `image/png` Blob.
#[cfg(target_arch = "wasm32")]
async fn fetch_and_normalize_png(url: &str) -> Result<web_sys::Blob, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let win = web_sys::window().ok_or_else(|| "Window unavailable".to_owned())?;
    let opts = web_sys::RequestInit::new();
    opts.set_method("GET");
    // Enforce same-origin credentials and block redirects on network fetches.
    let _ = js_sys::Reflect::set(
        &opts,
        &wasm_bindgen::JsValue::from_str("credentials"),
        &wasm_bindgen::JsValue::from_str("same-origin"),
    );
    let _ = js_sys::Reflect::set(
        &opts,
        &wasm_bindgen::JsValue::from_str("redirect"),
        &wasm_bindgen::JsValue::from_str("error"),
    );

    let req = web_sys::Request::new_with_str_and_init(url, &opts)
        .map_err(|_| "Could not build image request".to_owned())?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|_| "Could not load image for copying".to_owned())?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| "Unexpected image fetch response".to_owned())?;
    if !resp.ok() {
        return Err(format!("Could not load image (HTTP {})", resp.status()));
    }
    if let Ok(Some(cl)) = resp.headers().get("content-length") {
        if let Ok(n) = cl.trim().parse::<usize>() {
            if n > MAX_IMAGE_COPY_BYTES {
                return Err("Image is too large to copy to clipboard".to_owned());
            }
        }
    }
    let blob_promise = resp
        .blob()
        .map_err(|_| "Could not read image bytes".to_owned())?;
    let blob_val = JsFuture::from(blob_promise)
        .await
        .map_err(|_| "Could not read image bytes".to_owned())?;
    let blob: web_sys::Blob = blob_val
        .dyn_into()
        .map_err(|_| "Unexpected image blob".to_owned())?;

    if (blob.size() as usize) > MAX_IMAGE_COPY_BYTES {
        return Err("Image is too large to copy to clipboard".to_owned());
    }
    let mime = blob.type_().to_ascii_lowercase();
    if !mime.is_empty() && !mime.starts_with("image/") {
        return Err("Target is not an image".to_owned());
    }

    // Normalize through an offscreen canvas to `image/png` (handles JPEG/WebP/GIF/SVG and strips
    // embedded metadata). If already `image/png` and canvas rasterization fails, keep the PNG blob.
    match blob_to_png_via_canvas(&win, &blob).await {
        Ok(png) => Ok(png),
        Err(err) if mime == "image/png" => {
            let _ = err;
            Ok(blob)
        }
        Err(err) => Err(err),
    }
}

#[cfg(target_arch = "wasm32")]
async fn blob_to_png_via_canvas(win: &web_sys::Window, blob: &web_sys::Blob) -> Result<web_sys::Blob, String> {
    use wasm_bindgen::{JsCast, closure::Closure};

    let obj_url = web_sys::Url::create_object_url_with_blob(blob)
        .map_err(|_| "Could not decode image".to_owned())?;

    let load_res = load_html_image(&obj_url).await;
    let _ = web_sys::Url::revoke_object_url(&obj_url);
    let img = load_res?;

    let nw = img.natural_width();
    let nh = img.natural_height();
    if nw == 0 || nh == 0 {
        return Err("Image has zero dimensions".to_owned());
    }
    let scale = if nw > MAX_CANVAS_DIM || nh > MAX_CANVAS_DIM {
        (MAX_CANVAS_DIM as f64 / nw.max(nh) as f64).min(1.0)
    } else {
        1.0
    };
    let cw = ((nw as f64 * scale).round() as u32).max(1);
    let ch = ((nh as f64 * scale).round() as u32).max(1);

    let doc = win.document().ok_or_else(|| "Document unavailable".to_owned())?;
    let canvas: web_sys::HtmlCanvasElement = doc
        .create_element("canvas")
        .map_err(|_| "Could not create canvas".to_owned())?
        .dyn_into()
        .map_err(|_| "Could not cast canvas".to_owned())?;
    canvas.set_width(cw);
    canvas.set_height(ch);

    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context("2d")
        .map_err(|_| "Canvas 2D context unavailable".to_owned())?
        .ok_or_else(|| "Canvas 2D context unavailable".to_owned())?
        .dyn_into()
        .map_err(|_| "Canvas 2D context cast failed".to_owned())?;
    ctx.draw_image_with_html_image_element_and_dw_and_dh(&img, 0.0, 0.0, cw as f64, ch as f64)
        .map_err(|_| "Could not render image to PNG".to_owned())?;

    let (tx, rx) = futures::channel::oneshot::channel::<Option<web_sys::Blob>>();
    let tx_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(tx)));
    let cb = Closure::once(move |b: wasm_bindgen::JsValue| {
        let blob_opt = b.dyn_into::<web_sys::Blob>().ok();
        if let Some(sender) = tx_cell.borrow_mut().take() {
            let _ = sender.send(blob_opt);
        }
    });
    canvas
        .to_blob_with_type(cb.as_ref().unchecked_ref(), "image/png")
        .map_err(|_| "Could not encode PNG".to_owned())?;

    let out = rx
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "PNG conversion returned empty blob".to_owned());
    drop(cb);
    out
}

#[cfg(target_arch = "wasm32")]
async fn load_html_image(src: &str) -> Result<web_sys::HtmlImageElement, String> {
    use wasm_bindgen::{JsCast, closure::Closure};

    let img = web_sys::HtmlImageElement::new().map_err(|_| "Could not construct image".to_owned())?;
    let (tx, rx) = futures::channel::oneshot::channel::<Result<(), String>>();
    let tx_ok = std::rc::Rc::new(std::cell::RefCell::new(Some(tx)));
    let tx_err = tx_ok.clone();

    let on_load = Closure::once(move || {
        if let Some(sender) = tx_ok.borrow_mut().take() {
            let _ = sender.send(Ok(()));
        }
    });
    let on_err = Closure::once(move || {
        if let Some(sender) = tx_err.borrow_mut().take() {
            let _ = sender.send(Err("Image failed to decode".to_owned()));
        }
    });
    img.set_onload(Some(on_load.as_ref().unchecked_ref()));
    img.set_onerror(Some(on_err.as_ref().unchecked_ref()));
    img.set_src(src);

    let res = rx
        .await
        .map_err(|_| "Image load cancelled".to_owned())?;
    img.set_onload(None);
    img.set_onerror(None);
    drop(on_load);
    drop(on_err);
    res.map(|()| img)
}

/// Returns `true` when the browser has a non-empty text selection (so `Ctrl+C` should copy text
/// rather than hijacking it for image copy).
#[cfg(target_arch = "wasm32")]
pub fn has_text_selection() -> bool {
    web_sys::window()
        .and_then(|w| w.get_selection().ok().flatten())
        .and_then(|s| s.to_string().as_string())
        .is_some_and(|t| !t.is_empty())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn has_text_selection() -> bool {
    false
}

/// Pure-data action for the optional "Open viewer" item in the root-mounted image context menu
/// (stores no child closures or DOM nodes in root state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageMenuOpen {
    PictureOverlay {
        pane: String,
        session: String,
        folder: String,
        url: String,
        name: String,
    },
    InCode {
        folder: String,
        file: String,
        from_pane: Option<String>,
    },
}

/// Active viewport-root image context menu descriptor (mounted outside CSS transforms
/// and `@container` panes so `position: fixed` lands at the exact cursor at 1:1 scale and never
/// collides with canvas pointer capture).
#[derive(Clone, PartialEq)]
pub struct ImageMenuReq {
    pub x: f64,
    pub y: f64,
    pub url: String,
    pub status: Signal<CopyStatus>,
    pub open: Option<ImageMenuOpen>,
}

#[derive(Clone, Copy)]
pub struct ImageMenuCtx(pub Signal<Option<ImageMenuReq>>);

pub fn open_image_menu(ctx: Option<ImageMenuCtx>, req: ImageMenuReq) {
    if let Some(ImageMenuCtx(mut slot)) = ctx {
        slot.set(Some(req));
    }
}

/// Viewport-root host for the floating image context menu, mounted once in `ChatPage`.
#[component]
pub fn ImageContextMenuHost() -> Element {
    let menu_ctx = try_use_context::<ImageMenuCtx>();
    let over = try_use_context::<super::picture_overlay::PictureCtx>();
    let pane_ctx = try_use_context::<super::PaneCtx>();
    let Some(ImageMenuCtx(mut slot)) = menu_ctx else {
        return rsx! {};
    };
    let Some(req) = slot() else {
        return rsx! {};
    };
    let on_open = req.open.clone().map(|action| {
        EventHandler::new(move |_: ()| match &action {
            ImageMenuOpen::PictureOverlay { pane, session, folder, url, name } => {
                super::picture_overlay::show_in_pane(
                    over,
                    pane.clone(),
                    session.clone(),
                    folder.clone(),
                    url.clone(),
                    name.clone(),
                );
            }
            ImageMenuOpen::InCode { folder, file, from_pane } => {
                if let Some(pctx) = pane_ctx {
                    pctx.on_intent.call(crate::model::ChatIntent::OpenInCode {
                        folder: folder.clone(),
                        path: format!("{}{}", wire::shows::CHAT_PICTURE, file),
                        line: None,
                        from_pane: from_pane.clone(),
                    });
                }
            }
        })
    });
    rsx! {
        ImageContextMenu {
            x: req.x,
            y: req.y,
            url: req.url,
            status: req.status,
            on_close: move |_| slot.set(None),
            on_open,
        }
    }
}

/// Floating Tokyo Night context menu for copying or opening an image (`Shift+Right-Click` keeps
/// the browser's native menu).
#[component]
pub fn ImageContextMenu(
    x: f64,
    y: f64,
    url: String,
    status: Signal<CopyStatus>,
    on_close: EventHandler<()>,
    #[props(default)] on_open: Option<EventHandler<()>>,
) -> Element {
    let (left, top) = {
        #[cfg(target_arch = "wasm32")]
        {
            let (vw, vh) = web_sys::window()
                .map(|w| {
                    (
                        w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1200.0),
                        w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(800.0),
                    )
                })
                .unwrap_or((1200.0, 800.0));
            (x.clamp(8.0, (vw - 188.0).max(8.0)), y.clamp(8.0, (vh - 96.0).max(8.0)))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            (x.max(8.0), y.max(8.0))
        }
    };

    rsx! {
        div {
            class: "fixed inset-0 z-40",
            onpointerdown: move |e: PointerEvent| e.stop_propagation(),
            onclick: move |e| { e.stop_propagation(); on_close.call(()); },
            oncontextmenu: move |e| { e.prevent_default(); e.stop_propagation(); on_close.call(()); },
        }
        div {
            class: "img-ctx-menu fixed z-50 w-[176px] rounded-[9px] border border-line2 bg-panel p-1 shadow-xl text-[12px] text-fg",
            role: "menu",
            "aria-label": "Image actions",
            style: "left: {left:.0}px; top: {top:.0}px;",
            onpointerdown: move |e: PointerEvent| e.stop_propagation(),
            onclick: move |e| e.stop_propagation(),
            button {
                r#type: "button",
                class: "img-ctx-copy w-full flex items-center gap-2 px-2.5 py-1.5 rounded-[6px] text-left cursor-pointer hover:bg-raised hover:text-fg-strong",
                onclick: move |e| {
                    e.stop_propagation();
                    trigger_copy_image(url.clone(), status);
                    on_close.call(());
                },
                span { class: "text-muted flex", super::CopyIcon {} }
                span { "Copy image" }
            }
            if let Some(open_cb) = on_open {
                button {
                    r#type: "button",
                    class: "img-ctx-open w-full flex items-center gap-2 px-2.5 py-1.5 rounded-[6px] text-left cursor-pointer hover:bg-raised hover:text-fg-strong",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_close.call(());
                        open_cb.call(());
                    },
                    span { class: "text-muted flex", super::Glyph { name: "image" } }
                    span { "Open viewer" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_copy_image_url_enforces_same_origin_and_safe_data_schemes() {
        let orig = Some("http://127.0.0.1:8318");

        // Relative same-origin paths allowed.
        assert_eq!(allowed_copy_image_url("/images/s1/pic.png", orig), Ok("/images/s1/pic.png".into()));
        assert_eq!(allowed_copy_image_url("/folder-files/77/a.webp?t=1", orig), Ok("/folder-files/77/a.webp?t=1".into()));

        // Same-origin HTTP and blob URLs allowed.
        assert_eq!(
            allowed_copy_image_url("http://127.0.0.1:8318/images/s1/pic.jpg", orig),
            Ok("http://127.0.0.1:8318/images/s1/pic.jpg".into())
        );
        assert_eq!(
            allowed_copy_image_url("blob:http://127.0.0.1:8318/abc-123", orig),
            Ok("blob:http://127.0.0.1:8318/abc-123".into())
        );

        // Raster data URLs allowed.
        assert!(allowed_copy_image_url("data:image/png;base64,iVBORw0KGgo=", orig).is_ok());
        assert!(allowed_copy_image_url("data:image/jpeg;base64,/9j/4AAQ", orig).is_ok());
        assert!(allowed_copy_image_url("data:image/webp;base64,UklGR", orig).is_ok());
        assert!(allowed_copy_image_url("data:image/gif;base64,R0lGOD", orig).is_ok());

        // Cross-origin, protocol-relative, active/script, and non-raster data URLs rejected.
        assert!(allowed_copy_image_url("https://evil.example/pic.png", orig).is_err());
        assert!(allowed_copy_image_url("http://127.0.0.1:9999/pic.png", orig).is_err());
        assert!(allowed_copy_image_url("//evil.example/pic.png", orig).is_err());
        assert!(allowed_copy_image_url(r"/\evil.example/pic.png", orig).is_err());
        assert!(allowed_copy_image_url("/\t/evil.example/pic.png", orig).is_err());
        assert!(allowed_copy_image_url("blob:https://evil.example/abc-123", orig).is_err());
        assert!(allowed_copy_image_url("javascript:alert(1)", orig).is_err());
        assert!(allowed_copy_image_url("file:///etc/passwd", orig).is_err());
        assert!(allowed_copy_image_url("data:image/svg+xml;base64,PHN2Zz4=", orig).is_err());
        assert!(allowed_copy_image_url("data:text/html,<script>alert(1)</script>", orig).is_err());
        assert!(allowed_copy_image_url("", orig).is_err());
    }
}
