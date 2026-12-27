//! The page's clock: now, and a sleep, through the browser's own (`js_sys::Date`, `setTimeout`).

use wasm_bindgen_futures::JsFuture;

/// Seconds since the Unix epoch.
pub fn now_secs() -> i64 {
    (js_sys::Date::now() / 1000.0) as i64
}

/// Resolve after `ms` milliseconds.
pub async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

/// Resolve on the next animation frame when the page is visible, or after `fallback_ms`
/// milliseconds if the window is backgrounded/hidden so background updates never stall.
pub async fn next_frame_or_ms(fallback_ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let hidden = w.document().is_some_and(|d| d.hidden());
            if !hidden {
                let _ = w.request_animation_frame(&resolve);
            }
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, fallback_ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

/// `2026-10-10T14:03:09Z` → seconds since the epoch (UTC only, as the host writes it).
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// A short age: `now`, `4 min`, `3 h`, `2 d`.
pub fn ago(then: i64, now: i64) -> String {
    let s = (now - then).max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}

/// When something was archived, as the list says it: `now`, `4 min`, `3 h`, `yesterday`, ``.
pub fn when(then: i64, now: i64) -> String {
    let s = (now - then).max(0);
    let off = js_sys::Date::new_0().get_timezone_offset() as i64 * 60;
    let day = |t: i64| (t - off).div_euclid(86_400);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        _ if day(then) == day(now) => format!("{} h", s / 3600),
        _ if day(then) + 1 == day(now) => "yesterday".into(),
        _ => day_month(then),
    }
}

/// ``, in local time.
pub fn day_month(t: i64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(t as f64 * 1000.0));
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {}", d.get_date(), M[d.get_month() as usize % 12])
}

/// `today at 22:40`, `yesterday at 9:05`, ` at 14:00`, in local time.
pub fn day_and_time(t: i64, now: i64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(t as f64 * 1000.0));
    let off = js_sys::Date::new_0().get_timezone_offset() as i64 * 60;
    let day = |t: i64| (t - off).div_euclid(86_400);
    let hm = format!("{}:{:02}", d.get_hours(), d.get_minutes());
    if day(t) == day(now) {
        format!("today at {hm}")
    } else if day(t) + 1 == day(now) {
        format!("yesterday at {hm}")
    } else {
        format!("{} at {hm}", day_month(t))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses() {
        assert_eq!(super::parse_rfc3339("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(super::parse_rfc3339("2026-10-10T00:00:00Z"), Some(1_791_590_400));
        assert_eq!(super::ago(0, 125), "2 min");
    }
}

/// Format an RFC 3339 UTC timestamp (`2026-10-10T14:03:09Z`) as local `HH:MM` in the browser
/// (falling back to the UTC `HH:MM` slice in native unit tests where `js_sys::Date` is unavailable).
pub fn local_hhmm(ts: &str) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(secs) = parse_rfc3339(ts) {
            let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.0));
            return format!("{:02}:{:02}", d.get_hours(), d.get_minutes());
        }
    }
    if let Some((_, t)) = ts.split_once('T') {
        let hm: String = t.chars().take(5).collect();
        if hm.len() == 5 {
            return hm;
        }
    }
    ts.to_owned()
}

/// Now as RFC 3339 UTC, to the second (`2026-10-14T10:00:00Z`), as the host writes it.
pub fn now_rfc3339() -> String {
    let iso: String = js_sys::Date::new_0().to_iso_string().into();
    // `2026-10-14T10:00:00.123Z` → without the milliseconds.
    match iso.get(..19) {
        Some(s) => format!("{s}Z"),
        None => iso,
    }
}
