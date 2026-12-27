//! Shared generic same-origin JSON HTTP helper for isolated prototype UI adapters.
//!
//! Always sends `POST` or `PUT` with `Content-Type: application/json` so browsers attach the
//! `Origin` header required by the Gateway's same-origin settings guard and enforce CORS preflight.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct FeatureApiError {
    pub status: u16,
    pub code: Option<String>,
    pub message: String,
    pub detail: Option<Value>,
}

#[cfg(target_arch = "wasm32")]
async fn send_json(method: &str, url: &str, body: &Value) -> Result<Value, FeatureApiError> {
    use wasm_bindgen::JsCast;
    use web_sys::{Headers, RequestInit, Response};

    let win = web_sys::window().ok_or_else(|| FeatureApiError {
        status: 0,
        code: None,
        message: "browser window unavailable".into(),
        detail: None,
    })?;
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|_| FeatureApiError {
        status: 0,
        code: None,
        message: "failed to create request headers".into(),
        detail: None,
    })?;
    let _ = headers.set("Content-Type", "application/json");
    let _ = headers.set("Accept", "application/json");
    let encoded = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    init.set_body(&wasm_bindgen::JsValue::from_str(&encoded));
    init.set_headers(&headers);

    let resp_val = wasm_bindgen_futures::JsFuture::from(win.fetch_with_str_and_init(url, &init))
        .await
        .map_err(|e| FeatureApiError {
            status: 0,
            code: None,
            message: format!(
                "request failed: {}",
                e.as_string().unwrap_or_else(|| "network error".into())
            ),
            detail: None,
        })?;
    let resp: Response = resp_val.dyn_into().map_err(|_| FeatureApiError {
        status: 0,
        code: None,
        message: "invalid response".into(),
        detail: None,
    })?;
    let status = resp.status();
    let text_promise = resp.text().map_err(|_| FeatureApiError {
        status,
        code: None,
        message: format!("HTTP {status}"),
        detail: None,
    })?;
    let text = wasm_bindgen_futures::JsFuture::from(text_promise)
        .await
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        Ok(parsed)
    } else {
        let code = parsed
            .get("code")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .or_else(|| {
                parsed
                    .get("error")
                    .and_then(|e| e.as_str().or_else(|| e.get("code").and_then(|c| c.as_str())))
                    .map(str::to_owned)
            });
        let message = parsed
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        let detail = parsed.get("detail").cloned();
        Err(FeatureApiError {
            status,
            code,
            message,
            detail,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn send_json(_method: &str, _url: &str, _body: &Value) -> Result<Value, FeatureApiError> {
    Err(FeatureApiError {
        status: 0,
        code: None,
        message: "browser fetch unavailable on native target".into(),
        detail: None,
    })
}

pub async fn feature_post_json(url: &str, body: &Value) -> Result<Value, FeatureApiError> {
    send_json("POST", url, body).await
}

pub async fn feature_put_json(url: &str, body: &Value) -> Result<Value, FeatureApiError> {
    send_json("PUT", url, body).await
}
