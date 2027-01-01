//! Pure transcript-to-Datalake message & asset normalizer (`host/src/memory_capture/normalize.rs`).
//!
//! Guarantees:
//! - Canonical `(role, kind)` pairs matching Datalake & `host/src/memory.rs:506`:
//!   `("user", "message")`, `("mail", "mail")`, `("system", "task_notification")`,
//!   `("system", "system_notice")`, `("assistant", "response")`, `("assistant", "thinking")`,
//!   `("assistant", "tool_call")`, and `("tool", "result")`.
//! - Honest timestamps: reads `RecordedLine.at` first, then `wire::at_of(n)` for backward
//!   compatibility with pre-v2 transcripts, else `""` — NEVER fabricating today's clock on undated replays.
//! - Zero base64 leaks: NEVER calls `toolimages::restore`; replaces lifted/inline binary assets with
//!   canonical `[<kind> sha256:<hex>]` markers (`memory_rows.rs:787`) and emits `AssetUpload` records
//!   for fail-closed `POST /intake/asset` upload prior to `POST /intake/session`.
//! - Deterministic single-message UTF-8 byte ceiling (`MAX_SINGLE_MSG_TEXT_BYTES = 1_400_000`) applied
//!   before `h_{i+1}` chain hashing so no single message can ever wedge on Axum's 2 MiB default limit.

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::memory::Kept;
use crate::transcript::RecordedLine;

/// Deterministic JSON-serialized byte ceiling for a single message's `text` string (including
/// enclosing quotes and all JSON escapes), strictly below `MAX_DELTA_BYTES` (1 MiB) and Axum's
/// default 2 MiB `/intake/session` limit even under worst-case `6x` control-character escaping.
pub const MAX_SINGLE_MSG_JSON_BYTES: usize = 950_000;

/// Exact byte length of `ch` when serialized inside a JSON string by `serde_json`.
#[inline]
fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6, // \u00XX
        c => c.len_utf8(),
    }
}

/// Exact serialized byte length of `serde_json::to_string(s)` (including enclosing `"` quotes).
pub fn json_serialized_str_len(s: &str) -> usize {
    2 + s.chars().map(json_escaped_char_len).sum::<usize>()
}

/// Binary asset extracted from a normalized message, ready for idempotent `POST /intake/asset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetUpload {
    pub bytes: Vec<u8>,
    pub kind: String,
    pub mime: String,
    pub sha256: String,
    pub marker: String,
}

/// One normalized message ready for Datalake `POST /intake/session`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedMsg {
    pub role: String,
    pub kind: String,
    pub text: String,
    pub ts: String,
    pub assets: Vec<AssetUpload>,
    /// Byte offset in the transcript immediately after the last line folded into this message.
    pub end_offset: u64,
    /// Transcript `seq` of the last line folded into this message.
    pub transcript_seq: u64,
}

/// Result of normalizing a contiguous slice of transcript lines.
#[derive(Debug, Clone, Default)]
pub struct NormalizedSlice {
    pub messages: Vec<NormalizedMsg>,
    /// Byte offset up to which lines were safely committed (`0` when no committable boundary existed).
    pub committed_offset: u64,
    /// Highest transcript `seq` committed.
    pub last_transcript_seq: u64,
    /// First non-empty RFC 3339 timestamp observed among committed lines (for `Delta.created`).
    pub first_live_ts: Option<String>,
}

/// `h_0 = sha256("")`, matching Datalake `intake.rs:88` and `memory_rows.rs:136`.
pub fn h0() -> String {
    sha256_hex(b"")
}

/// `h_{i+1} = sha256(prev + "\x1f" + role + "\x1f" + kind + "\x1f" + text)`, matching `intake.rs:94`.
pub fn step_hash(prev: &str, role: &str, kind: &str, text: &str) -> String {
    let mut d = Sha256::new();
    d.update(prev.as_bytes());
    d.update(b"\x1f");
    d.update(role.as_bytes());
    d.update(b"\x1f");
    d.update(kind.as_bytes());
    d.update(b"\x1f");
    d.update(text.as_bytes());
    hex_lower(&d.finalize())
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

/// Classify an asset's `kind` from its MIME type, matching `agent-slots/src/memory_rows.rs:769-777`.
pub fn asset_kind_for_mime(mime: &str) -> String {
    if mime.starts_with("image/") {
        "image".into()
    } else if mime == "application/pdf" {
        "document".into()
    } else if let Some((head, _)) = mime.split_once('/') {
        if head.is_empty() { "unknown".into() } else { head.into() }
    } else {
        "unknown".into()
    }
}

fn make_asset(bytes: Vec<u8>, kind_hint: Option<&str>, mime_hint: &str) -> AssetUpload {
    let mime = crate::toolimages::mime_of_bytes(&bytes)
        .unwrap_or(if mime_hint.is_empty() { "application/octet-stream" } else { mime_hint })
        .to_owned();
    let kind = kind_hint
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| asset_kind_for_mime(&mime));
    let sha256 = sha256_hex(&bytes);
    let marker = format!("[{kind} sha256:{sha256}]");
    AssetUpload { bytes, kind, mime, sha256, marker }
}

fn decode_b64_or_data_url(raw: &str, default_mime: &str) -> Option<(Vec<u8>, String)> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (header, payload) = rest.split_once(',')?;
        let parts: Vec<&str> = header.split(';').collect();
        let mime = if !parts[0].is_empty() { parts[0] } else { default_mime };
        let bytes = if parts[1..].contains(&"base64") {
            base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()?
        } else {
            payload.as_bytes().to_vec()
        };
        if bytes.is_empty() {
            return None;
        }
        Some((bytes, mime.to_owned()))
    } else {
        if trimmed.is_empty() || !trimmed.is_ascii() {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(trimmed).ok()?;
        if bytes.is_empty() {
            return None;
        }
        Some((bytes, default_mime.to_owned()))
    }
}

/// Extract text and/or binary asset from one user content block.
/// Returns `(text_piece, is_marker_block, optional_asset)`.
fn normalize_user_block(content: &Value, session: &str, kept: &Kept) -> Option<(String, bool, Option<AssetUpload>)> {
    match content.get("type").and_then(|t| t.as_str()) {
        Some("text") => {
            let t = content.get("text").and_then(|t| t.as_str()).unwrap_or("");
            Some((t.to_owned(), false, None))
        }
        Some("image") => {
            let mime_hint = content.get("mimeType").and_then(|m| m.as_str()).unwrap_or("image/png");
            let bytes_and_mime = content
                .get("data")
                .and_then(|d| d.as_str())
                .filter(|d| !d.is_empty())
                .and_then(|d| decode_b64_or_data_url(d, mime_hint))
                .or_else(|| {
                    let file = content.pointer("/_meta/agentChat/image").and_then(|f| f.as_str())?;
                    let b = std::fs::read(kept.images.join(file)).ok()?;
                    if b.is_empty() { None } else { Some((b, mime_hint.to_owned())) }
                })?;
            let asset = make_asset(bytes_and_mime.0, Some("image"), &bytes_and_mime.1);
            let marker = asset.marker.clone();
            Some((marker, true, Some(asset)))
        }
        Some("resource") => {
            let r = content.get("resource")?;
            let uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let name = uri.rsplit('/').next().unwrap_or(uri).replace("%20", " ");
            let mime_hint = r.get("mimeType").and_then(|m| m.as_str()).unwrap_or("application/octet-stream");
            if let Some(t) = r.get("text").and_then(|t| t.as_str()) {
                return Some((format!("\n[file {name}]\n{t}"), false, None));
            }
            let bytes = r
                .get("blob")
                .and_then(|b| b.as_str())
                .filter(|b| !b.is_empty())
                .and_then(|b| decode_b64_or_data_url(b, mime_hint).map(|(bytes, _)| bytes))
                .or_else(|| {
                    let dir = kept.uploads.join(crate::attach::session_dir(session));
                    std::fs::read_dir(dir)
                        .ok()?
                        .flatten()
                        .map(|d| d.path().join(&name))
                        .find(|p| p.is_file())
                        .and_then(|p| std::fs::read(p).ok())
                        .filter(|b| !b.is_empty())
                });
            match bytes {
                Some(b) => {
                    let asset = make_asset(b, None, mime_hint);
                    let marker = asset.marker.clone();
                    Some((marker, true, Some(asset)))
                }
                None => Some((format!("\n[file {name}]"), false, None)),
            }
        }
        Some("resource_link") => {
            let uri = content.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            Some((format!("\n[file {uri}]"), false, None))
        }
        _ => None,
    }
}

/// Recursively walk a `tool_call_update`'s `rawOutput` JSON, replacing BOTH lifted `_agentChat` images
/// (read straight from `kept.images` — NEVER calling `toolimages::restore`!) and unlifted inline
/// base64 / `data:` URL blobs with canonical `[<kind> sha256:<hex>]` markers.
fn sanitize_tool_output_value(val: &Value, kept: &Kept, assets: &mut Vec<AssetUpload>) -> Value {
    match val {
        Value::String(s) => {
            if s.starts_with("data:") {
                if let Some((bytes, mime)) = decode_b64_or_data_url(s, "application/octet-stream") {
                    let asset = make_asset(bytes, None, &mime);
                    let marker = asset.marker.clone();
                    assets.push(asset);
                    return Value::String(marker);
                }
            }
            Value::String(s.clone())
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|x| sanitize_tool_output_value(x, kept, assets)).collect())
        }
        Value::Object(map) => {
            // 1. Lifted image block written by `toolimages::lift` (`_agentChat.file`).
            if let Some(file) = map
                .get(wire::shows::OUT_KEY)
                .and_then(|m| m.get("file"))
                .and_then(|f| f.as_str())
            {
                if !kept.images.as_os_str().is_empty() {
                    if let Ok(bytes) = std::fs::read(kept.images.join(file)) {
                        if !bytes.is_empty() {
                            let mime_hint = map
                                .get("mimeType")
                                .or_else(|| map.get("mime_type"))
                                .or_else(|| map.get("source").and_then(|s| s.get("media_type")))
                                .and_then(|m| m.as_str())
                                .unwrap_or("image/png");
                            let asset = make_asset(bytes, Some("image"), mime_hint);
                            let marker = asset.marker.clone();
                            assets.push(asset);
                            return Value::String(marker);
                        }
                    }
                }
            }
            // 2. Unlifted `{type: "image", data: "..."}` or `{type: "image", source: {data: "...", media_type: "..."}}`.
            let ty = map.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if ty == "image" || ty == "document" {
                let inline_b64 = map
                    .get("data")
                    .and_then(|d| d.as_str())
                    .filter(|d| !d.is_empty())
                    .or_else(|| map.get("source").and_then(|s| s.get("data")).and_then(|d| d.as_str()).filter(|d| !d.is_empty()));
                if let Some(raw) = inline_b64 {
                    let mime_hint = map
                        .get("mimeType")
                        .or_else(|| map.get("mime_type"))
                        .or_else(|| map.get("source").and_then(|s| s.get("media_type")))
                        .and_then(|m| m.as_str())
                        .unwrap_or(if ty == "image" { "image/png" } else { "application/octet-stream" });
                    if let Some((bytes, mime)) = decode_b64_or_data_url(raw, mime_hint) {
                        let kind_hint = if ty == "image" { Some("image") } else { None };
                        let asset = make_asset(bytes, kind_hint, &mime);
                        let marker = asset.marker.clone();
                        assets.push(asset);
                        return Value::String(marker);
                    }
                }
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), sanitize_tool_output_value(v, kept, assets));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Deterministically cap a single message's text so its JSON-serialized representation
/// (`serde_json::to_string(&out).len()`) never exceeds `MAX_SINGLE_MSG_JSON_BYTES` (950 KB),
/// preserving UTF-8 char boundaries and appending an explicit truncation marker.
pub fn enforce_single_msg_ceiling(text: String) -> String {
    // Fast path: even worst-case 6x JSON escaping fits comfortably under the ceiling.
    if text.len().saturating_mul(6).saturating_add(2) <= MAX_SINGLE_MSG_JSON_BYTES {
        return text;
    }
    let orig_json_len = json_serialized_str_len(&text);
    if orig_json_len <= MAX_SINGLE_MSG_JSON_BYTES {
        return text;
    }
    let orig_len = text.len();
    let suffix = format!(
        "\n[truncated by pioneer-live-capture: original {orig_len} bytes ({orig_json_len} JSON bytes) exceeded 950 KB intake limit]"
    );
    let suffix_inner_json_len = json_serialized_str_len(&suffix).saturating_sub(2);
    let budget = MAX_SINGLE_MSG_JSON_BYTES.saturating_sub(2 + suffix_inner_json_len);
    let mut used = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let clen = json_escaped_char_len(ch);
        if used + clen > budget {
            break;
        }
        used += clen;
        end = idx + ch.len_utf8();
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&text[..end]);
    out.push_str(&suffix);
    debug_assert!(serde_json::to_string(&out).map(|s| s.len()).unwrap_or(0) <= MAX_SINGLE_MSG_JSON_BYTES);
    out
}

const SYSTEM_NOTICE_TAGS: &[&str] = &[
    "local-command-stdout",
    "local-command-stderr",
    "command-message",
    "system-reminder",
    "fork-boilerplate",
];

/// Returns true iff `s` (already trimmed) consists solely of one or more balanced
/// `<tag>...</tag>` blocks from `allowed_tags`, separated only by whitespace.
fn is_only_tag_blocks(s: &str, allowed_tags: &[&str]) -> bool {
    let mut rest = s;
    let mut count = 0usize;
    while !rest.is_empty() {
        let mut matched = false;
        for &tag in allowed_tags {
            let open = format!("<{tag}>");
            if let Some(after_open) = rest.strip_prefix(&open) {
                let close = format!("</{tag}>");
                let Some(end_idx) = after_open.find(&close) else {
                    return false;
                };
                rest = after_open[end_idx + close.len()..].trim_start();
                count += 1;
                matched = true;
                break;
            }
        }
        if !matched {
            return false;
        }
    }
    count > 0
}

/// Returns true iff `s` (already trimmed) is a `pydantic_ai_harness` `WarnNearLimits`
/// (or legacy `LimitWarner`) compaction warning message.
fn is_warn_near_limits(s: &str) -> bool {
    for marker in ["[WarnNearLimits]", "[LimitWarner]"] {
        if s == marker {
            return true;
        }
        if let Some(after) = s.strip_prefix(marker).and_then(|r| r.strip_prefix('\n')) {
            let line2 = after.lines().next().unwrap_or("");
            if line2.starts_with("URGENT: ") || line2.starts_with("CRITICAL: ") {
                return true;
            }
        }
    }
    false
}

/// Returns true iff `s` (already trimmed) matches the exact Pioneer Gateway delivered mail
/// envelope (`host/src/mail.rs:291-315`):
/// - Line 1: `Mail for <mailbox>, from <sender>`
/// - Top header block after `\n\n`: starts with `from: ` and contains a `to: ` line
/// - Ends with `\n\nFile: /<non-empty-path>`, optionally followed ONLY by `\n\n` and the
///   exact `mail-signed-by-its-mailbox` (`host/src/mail.rs:300`) trailer.
/// Rejects any leading or trailing human prose.
fn is_strict_pioneer_mail_envelope(s: &str) -> bool {
    let Some((first_line, after_first)) = s.split_once("\n\n") else {
        return false;
    };
    if first_line.contains('\n') {
        return false;
    }
    let Some(rest_first) = first_line.strip_prefix("Mail for ") else {
        return false;
    };
    let Some((mailbox, sender)) = rest_first.split_once(", from ") else {
        return false;
    };
    if mailbox.trim().is_empty() || sender.trim().is_empty() {
        return false;
    }
    let Some((header_block, _)) = after_first.split_once("\n\n") else {
        return false;
    };
    let mut header_lines = header_block.lines();
    if !header_lines.next().is_some_and(|l| l.starts_with("from: ")) {
        return false;
    }
    if !header_lines.any(|l| l.starts_with("to: ")) {
        return false;
    }
    let header_end = first_line.len() + 2 + header_block.len();
    let Some(file_idx) = s.rfind("\n\nFile: ") else {
        return false;
    };
    if file_idx < header_end {
        return false;
    }
    let after_file_prefix = &s[file_idx + "\n\nFile: ".len()..];
    let (file_path, tail) = match after_file_prefix.split_once('\n') {
        Some((p, t)) => (p, Some(t)),
        None => (after_file_prefix, None),
    };
    // Accept Unix absolute paths (`/…`) and Windows drive-letter absolute paths (`C:\…` or `C:/…`).
    let is_abs_path = |p: &str| -> bool {
        if let Some(rest) = p.strip_prefix('/') {
            !rest.trim().is_empty()
        } else {
            let b = p.as_bytes();
            b.len() >= 4
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/')
                && !p[3..].trim().is_empty()
        }
    };
    if !is_abs_path(file_path) {
        return false;
    }
    let Some(tail) = tail else {
        return true;
    };
    // Only the exact `host/src/mail.rs` trailer (current MCP-tool wording or historical raw-file wording)
    // after a blank line is allowed.
    let Some(trailer) = tail.strip_prefix('\n') else {
        return false;
    };
    let Some(r) = trailer.strip_prefix("You hold the mailbox `") else {
        return false;
    };
    // Current MCP-only trailer (`held_line` + optional `reply_hint_line`).
    if let Some((mb, rest)) = r.split_once("`: use `mail_send` to send mail (the Gateway stamps `from: ") {
        if mb.is_empty() || mb.contains('`') || mb.contains('\n') {
            return false;
        }
        let expected_held = format!(
            "{mb}` automatically) and `mail_list` to see available mailboxes."
        );
        if rest == expected_held {
            return true;
        }
        let Some(after_held) = rest.strip_prefix(&expected_held) else {
            return false;
        };
        let Some(reply_line) = after_held.strip_prefix("\nTo answer, call `mail_send` with `to: \"") else {
            return false;
        };
        if reply_line.contains('\n') || reply_line.contains('\r') {
            return false;
        }
        let Some((sender, after_sender)) = reply_line.split_once(
            "\"` and your reply in `body` (set `needs_reply: \"no\"` unless you need another reply).",
        ) else {
            return false;
        };
        return after_sender.is_empty() && wire::mail::valid_name(sender);
    }
    // Historical raw-file trailer (for pre-0.1.4 transcripts already recorded on disk).
    let Some((mb, rest)) = r.split_once("`: sign your mail `from: ") else {
        return false;
    };
    if mb.is_empty() || mb.contains('`') || mb.contains('\n') {
        return false;
    }
    let expected_held = format!(
        "{mb}`, exactly that and nothing else on the line, and ask for replies at to-{mb}/."
    );
    if rest == expected_held {
        return true;
    }
    let Some(after_held) = rest.strip_prefix(&expected_held) else {
        return false;
    };
    let Some(reply_line) = after_held.strip_prefix("\nTo answer, write a new file in ") else {
        return false;
    };
    if reply_line.contains('\n') || reply_line.contains('\r') {
        return false;
    }
    let marker = format!("/ named <YYYYMMDD-HHMM>-{mb}-answer.md: start it with `from: {mb}` and `to: ");
    let Some((dir_and_box, after_to)) = reply_line.split_once(&marker) else {
        return false;
    };
    let Some((folder_part, sender)) = dir_and_box
        .rsplit_once("/to-")
        .or_else(|| dir_and_box.rsplit_once("\\to-"))
    else {
        return false;
    };
    if !is_abs_path(folder_part) || folder_part.contains('`') || !wire::mail::valid_name(sender) {
        return false;
    }
    after_to == format!("{sender}`, then the other four header lines, an empty line, and your answer.")
}

/// Strict full-envelope fallback classifier for unmarked `ContentBlock::Text` user chunks
///
///
/// Returns `(role, kind, mergeable)`. Never uses substring matching so human speech quoting
/// `<task-notification>` or `"Mail for ..."` always stays `("user", "message", true)`.
pub fn classify_unmarked_user_text(text: &str) -> (&'static str, &'static str, bool) {
    let s = text.trim();
    if s.is_empty() {
        return ("user", "message", true);
    }
    if is_only_tag_blocks(s, &["task-notification"]) {
        return ("system", "task_notification", false);
    }
    if is_only_tag_blocks(s, SYSTEM_NOTICE_TAGS) || is_warn_near_limits(s) {
        return ("system", "system_notice", false);
    }
    if is_strict_pioneer_mail_envelope(s) {
        return ("mail", "mail", false);
    }
    ("user", "message", true)
}

/// Classify a typed ACP `UserMessageChunk` for Memory capture.
///
/// - `structured_roles == false`: always `("user", "message", true)` (exact flag-OFF parity).
/// - `structured_roles == true`:
///   1. Authoritative `_meta.agentChatMail` (`wire::mail_of`) -> `("mail", "mail", false)`
///   2. Authoritative `_meta.agentChatSystem` (`wire::system_notice_of`) -> `("system", "system_notice", false)`
///   3. Strict full-envelope fallback ONLY on `ContentBlock::Text` (never on image/resource blocks).
pub fn classify_user_chunk(
    chunk: &agent_client_protocol_schema::v1::ContentChunk,
    structured_roles: bool,
) -> (&'static str, &'static str, bool) {
    if !structured_roles {
        return ("user", "message", true);
    }
    if wire::mail_of(chunk).is_some() {
        return ("mail", "mail", false);
    }
    if wire::system_notice_of(chunk).is_some() {
        return ("system", "system_notice", false);
    }
    match &chunk.content {
        agent_client_protocol_schema::v1::ContentBlock::Text(t) => classify_unmarked_user_text(&t.text),
        _ => ("user", "message", true),
    }
}

/// Normalize a contiguous slice of `RecordedLine`s read from `byte_offset`.
///
/// - When `flush_eof == false` (active/streaming sessions), ONLY lines up through the last
///   complete `turn_end` boundary are consumed so streaming chunks are never split across deltas.
/// - When `flush_eof == true` (quiescent/immutable transcripts: earlier rewind branches, finished
///   sub-agents, or idle/closed chats caught up by sweep), all complete lines in `lines` are consumed.
pub fn normalize_lines(
    lines: &[RecordedLine],
    session: &str,
    kept: &Kept,
    flush_eof: bool,
) -> NormalizedSlice {
    normalize_lines_with_roles(lines, session, kept, flush_eof, false)
}

/// [`normalize_lines`] with explicit `structured_roles` (`memory-structured-roles` flag).
pub fn normalize_lines_with_roles(
    lines: &[RecordedLine],
    session: &str,
    kept: &Kept,
    flush_eof: bool,
    structured_roles: bool,
) -> NormalizedSlice {
    let slice = if flush_eof {
        lines
    } else {
        match lines.iter().rposition(|l| l.turn_end.is_some()) {
            Some(last_te) => &lines[..=last_te],
            None => return NormalizedSlice::default(),
        }
    };
    let Some(last_line) = slice.last() else {
        return NormalizedSlice::default();
    };
    let committed_offset = last_line.end_offset;
    let last_transcript_seq = last_line.seq;

    struct Acc {
        role: String,
        kind: String,
        text: String,
        last_was_marker: bool,
        mergeable: bool,
        ts: String,
        assets: Vec<AssetUpload>,
        end_offset: u64,
        transcript_seq: u64,
    }

    let mut acc: Vec<Acc> = Vec::new();
    let mut first_live_ts: Option<String> = None;

    let push = |acc: &mut Vec<Acc>,
                role: &str,
                kind: &str,
                piece: String,
                is_marker: bool,
                new_assets: Vec<AssetUpload>,
                ts: &str,
                end_offset: u64,
                transcript_seq: u64,
                merge: bool| {
        // Two-sided merge guard (Lock-In #4): never merge into a non-mergeable prior row,
        // and never merge a non-mergeable incoming row into a prior row.
        if merge {
            if let Some(last) = acc.last_mut() {
                if last.mergeable && last.role == role && last.kind == kind {
                    if (is_marker || last.last_was_marker) && !last.text.is_empty() && !piece.is_empty() && !last.text.ends_with('\n') && !piece.starts_with('\n') {
                        last.text.push('\n');
                    }
                    last.text.push_str(&piece);
                    last.last_was_marker = is_marker;
                    last.assets.extend(new_assets);
                    last.end_offset = end_offset;
                    last.transcript_seq = transcript_seq;
                    return;
                }
            }
        }
        acc.push(Acc {
            role: role.into(),
            kind: kind.into(),
            text: piece,
            last_was_marker: is_marker,
            mergeable: merge,
            ts: ts.into(),
            assets: new_assets,
            end_offset,
            transcript_seq,
        });
    };

    for l in slice {
        if l.turn_end.is_some() {
            // Separator prevents merging across turns; filtered out before emitting.
            acc.push(Acc {
                role: "meta".into(),
                kind: "turn_end".into(),
                text: String::new(),
                last_was_marker: false,
                mergeable: false,
                ts: String::new(),
                assets: Vec::new(),
                end_offset: l.end_offset,
                transcript_seq: l.seq,
            });
            continue;
        }
        let Some(n) = &l.update else { continue };
        let ts = l
            .at
            .clone()
            .or_else(|| wire::at_of(n).map(|ms| crate::rfc3339((ms / 1000.0) as i64)))
            .unwrap_or_default();
        if first_live_ts.is_none() && !ts.is_empty() {
            first_live_ts = Some(ts.clone());
        }
        let v = serde_json::to_value(&n.update).unwrap_or(Value::Null);
        if let agent_client_protocol_schema::v1::SessionUpdate::UserMessageChunk(chunk) = &n.update {
            let (role, msg_kind, merge) = classify_user_chunk(chunk, structured_roles);
            if let Some((piece, is_marker, asset)) = v.get("content").and_then(|c| normalize_user_block(c, session, kept)) {
                push(&mut acc, role, msg_kind, piece, is_marker, asset.into_iter().collect(), &ts, l.end_offset, l.seq, merge);
            }
            continue;
        }
        let kind = v.get("sessionUpdate").and_then(|k| k.as_str()).unwrap_or("");
        let t = v.pointer("/content/text").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "agent_message_chunk" => {
                push(&mut acc, "assistant", "response", t.to_owned(), false, Vec::new(), &ts, l.end_offset, l.seq, true);
            }
            "agent_thought_chunk" => {
                push(&mut acc, "assistant", "thinking", t.to_owned(), false, Vec::new(), &ts, l.end_offset, l.seq, true);
            }
            "tool_call" => {
                let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("");
                let input = v.get("rawInput").map(|i| i.to_string()).unwrap_or_default();
                push(&mut acc, "assistant", "tool_call", format!("{title}: {input}"), false, Vec::new(), &ts, l.end_offset, l.seq, false);
            }
            "tool_call_update" => {
                let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
                if status == "completed" || status == "failed" {
                    let mut out_assets = Vec::new();
                    let output = match v.get("rawOutput") {
                        Some(Value::String(s)) => match sanitize_tool_output_value(&Value::String(s.clone()), kept, &mut out_assets) {
                            Value::String(cleaned) => cleaned,
                            other => other.to_string(),
                        },
                        Some(o) => {
                            let cleaned = sanitize_tool_output_value(o, kept, &mut out_assets);
                            match cleaned {
                                Value::String(s) => s,
                                other => other.to_string(),
                            }
                        }
                        None => String::new(),
                    };
                    // Locked canonical pair: ("tool", "result") matching host/src/memory.rs:506.
                    push(&mut acc, "tool", "result", output, false, out_assets, &ts, l.end_offset, l.seq, false);
                }
            }
            _ => {}
        }
    }

    let messages = acc
        .into_iter()
        .filter(|m| !(m.role == "meta" && m.kind == "turn_end"))
        .map(|m| NormalizedMsg {
            role: m.role,
            kind: m.kind,
            text: enforce_single_msg_ceiling(m.text),
            ts: m.ts,
            assets: m.assets,
            end_offset: m.end_offset,
            transcript_seq: m.transcript_seq,
        })
        .collect();

    NormalizedSlice {
        messages,
        committed_offset,
        last_transcript_seq,
        first_live_ts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{
        ContentBlock, ContentChunk, SessionId, SessionNotification, SessionUpdate, TextContent,
    };

    #[test]
    fn json_ceiling_caps_escaped_quotes_and_control_bytes_strictly_below_budget() {
        let quotes = "\"".repeat(1_200_000);
        let q_out = enforce_single_msg_ceiling(quotes);
        assert!(q_out.contains("[truncated"));
        assert!(serde_json::to_string(&q_out).unwrap().len() <= MAX_SINGLE_MSG_JSON_BYTES);

        let ctrls = "\x01".repeat(400_000);
        let c_out = enforce_single_msg_ceiling(ctrls);
        assert!(c_out.contains("[truncated"));
        assert!(serde_json::to_string(&c_out).unwrap().len() <= MAX_SINGLE_MSG_JSON_BYTES);

        // Multi-byte UTF-8 boundary safety under heavy escaping
        let mixed = "\"🔥\x07".repeat(250_000);
        let m_out = enforce_single_msg_ceiling(mixed);
        assert!(m_out.contains("[truncated"));
        assert!(serde_json::to_string(&m_out).unwrap().len() <= MAX_SINGLE_MSG_JSON_BYTES);
    }

    #[test]
    fn undated_mirrored_event_without_agentchat_at_normalizes_with_empty_ts() {
        let mut n = SessionNotification::new(
            SessionId::new("pio_mirror_test"),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
                "mirrored without timestamp",
            )))),
        );
        // Matches `sync_mirror` honest-timestamp shape: `{ "seq": 1 }` with NO fabricated `"at"`.
        let mut meta = serde_json::Map::new();
        meta.insert("agentChat".into(), serde_json::json!({ "seq": 1 }));
        n.meta = Some(meta);
        let lines = vec![RecordedLine {
            seq: 1,
            at: None,
            update: Some(n),
            turn_end: None,
            end_offset: 120,
        }];
        let slice = normalize_lines(&lines, "pio_mirror_test", &Kept::default(), true);
        assert_eq!(slice.messages.len(), 1);
        assert_eq!(slice.messages[0].ts, "");
        assert_eq!(slice.first_live_ts, None);
    }

    fn make_user_line(seq: u64, chunk: ContentChunk) -> RecordedLine {
        RecordedLine {
            seq,
            at: Some(format!("2026-12-15T20:00:{:02}Z", seq % 60)),
            update: Some(SessionNotification::new(
                SessionId::new("pio_roles_test"),
                SessionUpdate::UserMessageChunk(chunk),
            )),
            turn_end: None,
            end_offset: seq * 100,
        }
    }

    fn make_mail_chunk(text: &str, from: &str, mailbox: &str) -> ContentChunk {
        let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
        let mail = wire::mail::MailMeta {
            mailbox: mailbox.into(),
            file: "20261215-2000-test-msg.md".into(),
            path: format!("/data/home/user/agent-mailbox/to-{mailbox}/20261215-2000-test-msg.md"),
            project: Some("Pioneer".into()),
            header: wire::mail::MailHeader {
                from: from.into(),
                to: mailbox.into(),
                kind: "request".into(),
                re: "-".into(),
                needs_reply: "yes".into(),
                touches: "pioneer-chat".into(),
            },
            words: "body".into(),
            sender_chat: None,
        };
        let mut meta = serde_json::Map::new();
        meta.insert("agentChatMail".into(), serde_json::to_value(mail).unwrap());
        chunk.meta = Some(meta);
        chunk
    }

    #[test]
    fn structured_roles_shared_positive_and_negative_matrix() {
        // --- Positive vectors (structured_roles = true) ---
        // 1. Authoritative _meta.agentChatMail (even arbitrary text) -> ("mail", "mail", false)
        let mc = make_mail_chunk("arbitrary mail body", "lead-alpha", "worker-alpha");
        assert_eq!(classify_user_chunk(&mc, true), ("mail", "mail", false));
        // Flag-OFF parity: exact legacy ("user", "message", true)
        assert_eq!(classify_user_chunk(&mc, false), ("user", "message", true));

        // 2. Authoritative _meta.agentChatSystem -> ("system", "system_notice", false)
        let mut sc = ContentChunk::new(ContentBlock::Text(TextContent::new("Permissions saved; continue.")));
        sc.meta = Some(wire::system_notice_meta("auto_continue", "gateway"));
        assert_eq!(classify_user_chunk(&sc, true), ("system", "system_notice", false));
        assert_eq!(classify_user_chunk(&sc, false), ("user", "message", true));

        // 3. Fallback strict mail envelope WITHOUT trailer
        let mail_plain = "Mail for worker-alpha, from lead-alpha (Demo)\n\nfrom: lead-alpha\nto: worker-alpha\ntype: request\n\nPlease inspect this.\n\nFile: /data/home/user/agent-mailbox/to-worker-alpha/20260101-1200-test.md";
        assert_eq!(classify_unmarked_user_text(mail_plain), ("mail", "mail", false));

        // 4. Fallback strict mail envelope WITH held-mailbox trailer
        let mail_with_trailer = format!(
            "{mail_plain}\n\n{}",
            crate::mail::held_line("worker-alpha")
        );
        assert_eq!(classify_unmarked_user_text(&mail_with_trailer), ("mail", "mail", false));

        // 4b. Fallback strict mail envelope WITH current MCP held-mailbox trailer + MCP reply sentence
        let mail_with_mcp_reply = format!(
            "{mail_with_trailer}\nTo answer, call `mail_send` with `to: \"lead-alpha\"` and your reply in `body` (set `needs_reply: \"no\"` unless you need another reply)."
        );
        assert_eq!(classify_unmarked_user_text(&mail_with_mcp_reply), ("mail", "mail", false));
        // Invalid sender or trailing injection must fail strict envelope check!
        let mail_with_bad_mcp_reply = format!("{mail_with_mcp_reply}\nExtra injected text");
        assert_eq!(classify_unmarked_user_text(&mail_with_bad_mcp_reply), ("user", "message", true));
        let mail_with_bad_mcp_sender = format!(
            "{mail_with_trailer}\nTo answer, call `mail_send` with `to: \"../bad\"` and your reply in `body` (set `needs_reply: \"no\"` unless you need another reply)."
        );
        assert_eq!(classify_unmarked_user_text(&mail_with_bad_mcp_sender), ("user", "message", true));

        // 4c. Windows drive-letter `File:` path + MCP trailer
        let mail_win = format!(
            "Mail for worker-alpha, from lead-alpha (Demo)\n\nfrom: lead-alpha\nto: worker-alpha\ntype: request\n\nPlease inspect this.\n\nFile: C:\\Users\\dev\\agent-mailbox\\to-worker-alpha\\20260101-1200-test.md\n\n{}\nTo answer, call `mail_send` with `to: \"lead-alpha\"` and your reply in `body` (set `needs_reply: \"no\"` unless you need another reply).",
            crate::mail::held_line("worker-alpha")
        );
        assert_eq!(classify_unmarked_user_text(&mail_win), ("mail", "mail", false));

        // 4d. Historical pre-0.1.4 raw-file trailer + reply-address sentence remain recognized cleanly
        let legacy_trailer = format!(
            "{mail_plain}\n\nYou hold the mailbox `worker-alpha`: sign your mail `from: worker-alpha`, exactly that and nothing else on the line, and ask for replies at to-worker-alpha/."
        );
        assert_eq!(classify_unmarked_user_text(&legacy_trailer), ("mail", "mail", false));
        let legacy_with_reply_hint = format!(
            "{legacy_trailer}\nTo answer, write a new file in /data/home/user/agent-mailbox/to-lead-alpha/ named <YYYYMMDD-HHMM>-worker-alpha-answer.md: start it with `from: worker-alpha` and `to: lead-alpha`, then the other four header lines, an empty line, and your answer."
        );
        assert_eq!(classify_unmarked_user_text(&legacy_with_reply_hint), ("mail", "mail", false));
        let legacy_with_mismatch_sender = format!(
            "{legacy_trailer}\nTo answer, write a new file in /data/home/user/agent-mailbox/to-lead-alpha/ named <YYYYMMDD-HHMM>-worker-alpha-answer.md: start it with `from: worker-alpha` and `to: other-box`, then the other four header lines, an empty line, and your answer."
        );
        assert_eq!(classify_unmarked_user_text(&legacy_with_mismatch_sender), ("user", "message", true));

        // 5. Fallback mail whose body quotes another File: / line before real trailing File: /
        let mail_quoted_file = "Mail for worker-alpha, from reviewer-alpha (Demo)\n\nfrom: reviewer-alpha\nto: worker-alpha\n\nQuoted:\n\nFile: /tmp/other.md\n\nStill body.\n\nFile: /data/home/user/agent-mailbox/to-worker-alpha/20260101-1201-reply.md";
        assert_eq!(classify_unmarked_user_text(mail_quoted_file), ("mail", "mail", false));

        // 6. Single & multi-block <task-notification> -> ("system", "task_notification", false)
        assert_eq!(
            classify_unmarked_user_text("<task-notification>\n<task-id>abc</task-id><status>completed</status>\n</task-notification>"),
            ("system", "task_notification", false)
        );
        assert_eq!(
            classify_unmarked_user_text("  <task-notification>one</task-notification>\n\n<task-notification>two</task-notification>  "),
            ("system", "task_notification", false)
        );

        // 7. All 5 CLI wrappers + [WarnNearLimits] -> ("system", "system_notice", false)
        for sample in [
            "<local-command-stdout>ok</local-command-stdout>",
            "<local-command-stderr>err</local-command-stderr>",
            "<command-message>compact</command-message>",
            "<system-reminder>keep going</system-reminder>",
            "<fork-boilerplate>forked</fork-boilerplate>",
            "<command-message>status</command-message>\n<local-command-stdout>clean</local-command-stdout>",
            "[WarnNearLimits]\nURGENT: Configured run limits are approaching.\n- context at 90%\nWrap up.",
            "[WarnNearLimits]\nCRITICAL: Configured run limits are approaching.\n- 2 iterations left",
        ] {
            assert_eq!(
                classify_unmarked_user_text(sample),
                ("system", "system_notice", false),
                "expected system_notice for: {sample}"
            );
        }

        // --- Negative vectors (all must stay ("user", "message", true)) ---
        for human in [
            "[Request interrupted by user]",
            "<image>foo.png</image>",
            "[image1]",
            "<send_user_message_question_reply>yes</send_user_message_question_reply>",
            "<pasted_content>some pasted text</pasted_content>",
            "fix the <task-notification> role bug in raw",
            "<task-notification>abc</task-notification> please inspect why this fired",
            "Look at this mail:\n\nMail for worker-alpha, from lead-alpha\n\nfrom: lead-alpha\nto: worker-alpha\n\nhi\n\nFile: /tmp/a.md",
            &format!("{mail_plain}\n\nUser: please reply to this"),
            "Mail for worker-alpha, from lead-alpha\n\njust talking about mail with no header",
            "Why did [WarnNearLimits] trigger on that chat?",
        ] {
            assert_eq!(
                classify_unmarked_user_text(human),
                ("user", "message", true),
                "human input must stay (user, message): {human}"
            );
        }

        // Non-Text content block (e.g. Image) with no _meta MUST stay ("user", "message", true)
        let img_chunk = ContentChunk::new(ContentBlock::Image(
            agent_client_protocol_schema::v1::ImageContent::new("AAAA", "image/png"),
        ));
        assert_eq!(classify_user_chunk(&img_chunk, true), ("user", "message", true));
    }

    #[test]
    fn two_sided_no_merge_keeps_batched_mails_and_adjacent_human_rows_atomic() {
        let mail1 = make_mail_chunk("Mail 1 from lead", "lead-alpha", "worker-alpha");
        let mail2 = make_mail_chunk("Mail 2 from reviewer", "reviewer-alpha", "worker-alpha");
        let notif1 = ContentChunk::new(ContentBlock::Text(TextContent::new("<task-notification>t1</task-notification>")));
        let notif2 = ContentChunk::new(ContentBlock::Text(TextContent::new("<task-notification>t2</task-notification>")));
        let human1 = ContentChunk::new(ContentBlock::Text(TextContent::new("hello ")));
        let human2 = ContentChunk::new(ContentBlock::Text(TextContent::new("world")));

        let lines = vec![
            make_user_line(1, mail1),
            make_user_line(2, mail2),
            make_user_line(3, notif1),
            make_user_line(4, notif2),
            make_user_line(5, human1),
            make_user_line(6, human2),
        ];

        // Flag ON: batched mails & notifications stay atomic (never merged), while human chunks still merge.
        let on = normalize_lines_with_roles(&lines, "pio_roles_test", &Kept::default(), true, true);
        let pairs: Vec<(&str, &str, &str)> = on
            .messages
            .iter()
            .map(|m| (m.role.as_str(), m.kind.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("mail", "mail", "Mail 1 from lead"),
                ("mail", "mail", "Mail 2 from reviewer"),
                ("system", "task_notification", "<task-notification>t1</task-notification>"),
                ("system", "task_notification", "<task-notification>t2</task-notification>"),
                ("user", "message", "hello world"),
            ]
        );

        // Flag OFF: exact legacy parity — all user chunks in one turn merge into 1 ("user", "message").
        let off = normalize_lines_with_roles(&lines, "pio_roles_test", &Kept::default(), true, false);
        assert_eq!(off.messages.len(), 1);
        assert_eq!((off.messages[0].role.as_str(), off.messages[0].kind.as_str()), ("user", "message"));
    }
}
