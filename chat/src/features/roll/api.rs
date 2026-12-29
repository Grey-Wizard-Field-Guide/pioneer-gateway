//! Typed HTTP API helpers for `roll-agent-preview` and generic declarative Prototype Settings.
//!
//! Calls `/api/features/<flag>/<method>` directly over same-origin `fetch` (strictly gated by
//! `HostState::require_flag` on the Gateway; returns `404 FEATURE_DISABLED` when OFF).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub code: Option<String>,
    pub message: String,
    pub detail: Option<Value>,
}

impl ApiError {
    pub fn is_instructions_changed(&self) -> bool {
        self.status == 409 && self.code.as_deref() == Some("INSTRUCTIONS_CHANGED")
    }

    pub fn is_summarizer_changed(&self) -> bool {
        self.status == 409 && self.code.as_deref() == Some("SUMMARIZER_CHANGED")
    }
}

#[cfg(target_arch = "wasm32")]
async fn fetch_json(method: &str, url: &str, body: Option<&Value>) -> Result<Value, ApiError> {
    use wasm_bindgen::JsCast;
    use web_sys::{Headers, RequestInit, Response};

    let win = web_sys::window().ok_or_else(|| ApiError {
        status: 0,
        code: None,
        message: "browser window unavailable".into(),
        detail: None,
    })?;
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|_| ApiError {
        status: 0,
        code: None,
        message: "failed to create request headers".into(),
        detail: None,
    })?;
    if let Some(b) = body {
        let _ = headers.set("Content-Type", "application/json");
        let s = serde_json::to_string(b).unwrap_or_else(|_| "{}".into());
        init.set_body(&wasm_bindgen::JsValue::from_str(&s));
    }
    init.set_headers(&headers);

    let resp_val = wasm_bindgen_futures::JsFuture::from(win.fetch_with_str_and_init(url, &init))
        .await
        .map_err(|e| ApiError {
            status: 0,
            code: None,
            message: format!("request failed: {}", e.as_string().unwrap_or_else(|| "network error".into())),
            detail: None,
        })?;
    let resp: Response = resp_val.dyn_into().map_err(|_| ApiError {
        status: 0,
        code: None,
        message: "invalid response".into(),
        detail: None,
    })?;
    let status = resp.status();
    let text_promise = resp.text().map_err(|_| ApiError {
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
        Ok(parsed.get("result").cloned().unwrap_or(parsed))
    } else {
        let code = parsed
            .get("code")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .or_else(|| {
                parsed
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            });
        let message = parsed
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        let detail = parsed
            .get("detail")
            .cloned()
            .or_else(|| parsed.get("summarizer_status").cloned());
        Err(ApiError { status, code, message, detail })
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn fetch_json(_method: &str, _url: &str, _body: Option<&Value>) -> Result<Value, ApiError> {
    Err(ApiError {
        status: 0,
        code: None,
        message: "browser fetch unavailable on native target".into(),
        detail: None,
    })
}

pub async fn get_feature(flag: &str, method: &str) -> Result<Value, ApiError> {
    // Use POST with an empty body (treated identically to GET with `params: null` by
    // `http_feature_post`) so browsers always send the `Origin` header required by
    // `HostGuard::check_settings_auth_for_peer`.
    fetch_json("POST", &format!("/api/features/{flag}/{method}"), None).await
}

pub async fn post_feature(flag: &str, method: &str, params: &Value) -> Result<Value, ApiError> {
    fetch_json("POST", &format!("/api/features/{flag}/{method}"), Some(params)).await
}

pub async fn put_feature(flag: &str, method: &str, params: &Value) -> Result<Value, ApiError> {
    fetch_json("PUT", &format!("/api/features/{flag}/{method}"), Some(params)).await
}

// ---- Frontend DTOs (decoupled from `feature-slots` crate) ----

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentSessionRefDto {
    pub session_id: String,
    pub folder: String,
    #[serde(default)]
    pub memory_id: Option<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub attached_at: String,
    #[serde(default)]
    pub rolled_from_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChangedDto {
    #[serde(default)]
    pub role_changed: bool,
    #[serde(default)]
    pub mission_changed: bool,
    #[serde(default)]
    pub rules_changed: bool,
    #[serde(default)]
    pub any_changed: bool,
    #[serde(default)]
    pub changed_fields: Vec<String>,
    #[serde(default)]
    pub preview_role_hash: String,
    #[serde(default)]
    pub preview_mission_hash: String,
    #[serde(default)]
    pub preview_rules_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AiDraftedFieldsDto {
    #[serde(default)]
    pub role: bool,
    #[serde(default)]
    pub core_mission: bool,
    #[serde(default)]
    pub additional_instructions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SummarizerStatusDto {
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub destination_kind: Option<String>,
    #[serde(default)]
    pub destination_label: Option<String>,
    #[serde(default)]
    pub destination_fingerprint: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub memory_capture_enabled: bool,
    #[serde(default)]
    pub session_folder: String,
    #[serde(default)]
    pub session_title: String,
    #[serde(default)]
    pub existing_mailbox: Option<String>,
    #[serde(default)]
    pub existing_mailbox_owned: bool,
    #[serde(default)]
    pub existing_provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DraftFieldsDto {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub core_mission: Option<String>,
    #[serde(default)]
    pub additional_instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DraftResponseDto {
    #[serde(default)]
    pub draft: DraftFieldsDto,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub destination_label: String,
    #[serde(default)]
    pub ai_drafted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImportedFromDto {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub external_id: String,
    #[serde(default)]
    pub imported_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentRecordDto {
    pub agent_id: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<wire::icon::Icon>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub core_mission: String,
    #[serde(default)]
    pub additional_instructions: String,
    #[serde(default)]
    pub instructions_revision: u64,
    #[serde(default)]
    pub ai_drafted_fields: Option<AiDraftedFieldsDto>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub mailbox: Option<String>,
    #[serde(default)]
    pub merged_history_handles: Vec<String>,
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub active_session_id: Option<String>,
    #[serde(default)]
    pub sessions: Vec<AgentSessionRefDto>,
    #[serde(default)]
    pub imported_from: Option<ImportedFromDto>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub changed: Option<ChangedDto>,
    #[serde(default)]
    pub instructions_stale: bool,
    #[serde(default)]
    pub stale_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub session_id: String,
    pub folder: String,
    #[serde(default)]
    pub folder_name: String,
    pub agent: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: Option<wire::SessionState>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub elsewhere: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StraySampleFileDto {
    pub filename: String,
    #[serde(default)]
    pub from_header: String,
    #[serde(default)]
    pub modified_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnassignedMailboxStrayDto {
    pub name: String,
    #[serde(default)]
    pub chat: String,
    #[serde(default)]
    pub chat_title: String,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub unread_count: usize,
    #[serde(default)]
    pub done_count: usize,
    #[serde(default)]
    pub sample_files: Vec<StraySampleFileDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderOnDiskStrayDto {
    pub name: String,
    #[serde(default)]
    pub unread_count: usize,
    #[serde(default)]
    pub done_count: usize,
    #[serde(default)]
    pub latest_at: Option<String>,
    #[serde(default)]
    pub sample_files: Vec<StraySampleFileDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MailboxesStraysDto {
    #[serde(default)]
    pub unassigned: Vec<UnassignedMailboxStrayDto>,
    #[serde(default)]
    pub folders_on_disk: Vec<FolderOnDiskStrayDto>,
    #[serde(default)]
    pub total_strays: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MailboxHistoryItemDto {
    pub file: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub sender_matched_agent_id: Option<String>,
    #[serde(default)]
    pub sender_unverified: bool,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub delivered_via: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MailboxHistoryDto {
    #[serde(default)]
    pub handles: Vec<String>,
    #[serde(default)]
    pub items: Vec<MailboxHistoryItemDto>,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub privacy_omitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDto {
    pub id: String,
    pub label: String,
    pub kind: wire::AgentKind,
    #[serde(default)]
    pub window_tokens: u32,
    #[serde(default)]
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LegacyMailboxDto {
    pub name: String,
    pub chat: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub chat_title: String,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub folder_name: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub pending_count: usize,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MailboxSummaryDto {
    pub name: String,
    pub chat: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub alias_origin_folder: BTreeMap<String, String>,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessConversationRowDto {
    pub source: String,
    pub external_id: String,
    pub kind: wire::AgentKind,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub folder_path: String,
    #[serde(default)]
    pub folder_display: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub open_elsewhere: bool,
    #[serde(default)]
    pub running_note: Option<String>,
    #[serde(default)]
    pub matching_project_id: Option<String>,
    #[serde(default)]
    pub already_rolled: bool,
    #[serde(default)]
    pub in_private_project: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HarnessDraftResponseDto {
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub ai_drafted_fields: Vec<String>,
    #[serde(default)]
    pub draft_digest: String,
    #[serde(default)]
    pub summarizer_used: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RollSessionPreviewDto {
    pub session_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub attached_at: String,
    #[serde(default)]
    pub beats: u32,
    #[serde(default)]
    pub narrated_to: i64,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub budget: u32,
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub tokens: u32,
    #[serde(default)]
    pub memory_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnsummarizedDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub capture_enabled: bool,
    #[serde(default)]
    pub narrated_to: i64,
    #[serde(default)]
    pub included_count: usize,
    #[serde(default)]
    pub total_count: usize,
    #[serde(default)]
    pub trimmed: bool,
    #[serde(default)]
    pub tokens: u32,
    #[serde(default)]
    pub show_raw_count_in_default: bool,
    #[serde(default)]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RollPreviewDto {
    pub agent: AgentRecordDto,
    pub target_provider: String,
    #[serde(default)]
    pub current_provider: Option<String>,
    #[serde(default)]
    pub switching_provider: bool,
    #[serde(default)]
    pub providers: Vec<ProviderDto>,
    pub depth: String,
    pub token_max: u32,
    pub effective_budget: u32,
    pub window_tokens: u32,
    pub window_pct: u32,
    pub estimated_tokens: u32,
    #[serde(default)]
    pub changed: ChangedDto,
    #[serde(default)]
    pub role_changed: bool,
    #[serde(default)]
    pub mission_changed: bool,
    #[serde(default)]
    pub rules_changed: bool,
    #[serde(default)]
    pub preview_role_hash: String,
    #[serde(default)]
    pub preview_mission_hash: String,
    #[serde(default)]
    pub preview_rules_hash: String,
    #[serde(default)]
    pub sessions: Vec<RollSessionPreviewDto>,
    #[serde(default)]
    pub unsummarized: UnsummarizedDto,
    #[serde(default)]
    pub handoff_text: String,
    #[serde(default)]
    pub archive_old_session: bool,
}

/// Format token counts compactly (`1M`, `200k`, `32,000`, `18,400`).
pub fn format_window(tokens: u32) -> String {
    if tokens >= 1_000_000 && tokens % 1_000_000 == 0 {
        format!("{}M window", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens % 1_000 == 0 {
        format!("{}k window", tokens / 1_000)
    } else if tokens > 0 {
        format!("{} window", format_commas(tokens))
    } else {
        String::new()
    }
}

pub fn format_commas(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn short_folder_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// Resolve a runtime provider ID to its [`wire::AgentKind`] strictly from the live provider list
/// (zero hardcoded agent names in the page).
pub fn provider_kind_from(providers: &[ProviderDto], id: &str) -> Option<wire::AgentKind> {
    providers.iter().find(|p| p.id == id).map(|p| p.kind)
}

/// Returns `true` when `ag` must be hidden under the active page-side [`feature_slots::FeaturePrivacyHooks`].
pub fn agent_hidden(hooks: &feature_slots::FeaturePrivacyHooks, ag: &AgentRecordDto) -> bool {
    let folder = ag.folder.as_deref().unwrap_or("");
    if hooks.is_hidden(ag.active_session_id.as_deref(), folder) {
        return true;
    }
    ag.sessions
        .iter()
        .any(|s| hooks.is_hidden(Some(s.session_id.as_str()), &s.folder))
}

/// Format an agent's imported origin badge, omitting `external_id` strictly whenever Privacy Mode is ON.
pub fn format_imported_origin(
    hooks: &feature_slots::FeaturePrivacyHooks,
    origin: &ImportedFromDto,
    privacy_on: bool,
) -> String {
    let source = hooks.text(origin.source.trim());
    let label = if source.is_empty() {
        "external harness".to_owned()
    } else {
        source
    };
    if privacy_on || origin.external_id.trim().is_empty() {
        format!("Imported from {label}")
    } else {
        let short_id: String = origin.external_id.trim().chars().take(12).collect();
        format!("Imported from {label} ({short_id})")
    }
}

/// Mask any host or client error text uniformly through `FeaturePrivacyHooks` so folder paths,
/// project words, agent names, or mailboxes never leak inside error banners under Privacy Mode.
pub fn mask_error(hooks: &feature_slots::FeaturePrivacyHooks, raw: &str) -> String {
    hooks.text(raw)
}

/// Filter and mask a mailbox's forwarding aliases under Privacy Mode.
/// When `privacy_on` is true, any alias whose origin folder is unknown/missing OR hidden by
/// `hooks.is_hidden` is strictly omitted; remaining alias labels are masked via `hooks.text`.
pub fn visible_aliases(
    hooks: &feature_slots::FeaturePrivacyHooks,
    privacy_on: bool,
    aliases: &[String],
    origins: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    aliases
        .iter()
        .filter(|a| {
            if !privacy_on {
                return true;
            }
            let Some(origin) = origins.get(*a).map(String::as_str).filter(|s| !s.is_empty()) else {
                return false;
            };
            !hooks.is_hidden(None, origin)
        })
        .map(|a| (a.clone(), hooks.text(a)))
        .collect()
}

/// Neutral notice shown in place of editable agent-text forms whenever Privacy Mode is ON
/// (preventing unmasked text exposure in inputs AND preventing masked placeholders from being saved).
pub fn privacy_edit_blocked_notice() -> &'static str {
    "Privacy Mode is ON. Turn off Privacy Mode to edit, merge, convert, or roll agent profiles."
}

/// Mask a confirmation dialog's agent title and optional mailbox label consistently.
pub fn mask_confirm_subject(
    hooks: &feature_slots::FeaturePrivacyHooks,
    agent_name: &str,
    mailbox: Option<&str>,
) -> (String, Option<String>) {
    (
        hooks.text(agent_name),
        mailbox.map(|m| hooks.text(m)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_hooks_hide_private_agents_and_omit_imported_external_id() {
        let hooks = feature_slots::FeaturePrivacyHooks {
            hidden: |chat, folder| chat == Some("s-priv") || folder.starts_with("/priv"),
            mask_name: |_, _| "Folder 1".into(),
            mask_text: |t| t.replace("Acme", "[redacted]"),
        };

        let hidden_by_folder = AgentRecordDto {
            agent_id: "agt_1".into(),
            name: "Acme Bot".into(),
            folder: Some("/priv/repo".into()),
            ..Default::default()
        };
        assert!(agent_hidden(&hooks, &hidden_by_folder));

        let hidden_by_session = AgentRecordDto {
            agent_id: "agt_2".into(),
            name: "Visible Folder Bot".into(),
            folder: Some("/public/repo".into()),
            sessions: vec![AgentSessionRefDto {
                session_id: "s-priv".into(),
                folder: "/public/repo".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(agent_hidden(&hooks, &hidden_by_session));

        let visible = AgentRecordDto {
            agent_id: "agt_3".into(),
            name: "Acme Release Lead".into(),
            folder: Some("/public/repo".into()),
            ..Default::default()
        };
        assert!(!agent_hidden(&hooks, &visible));
        assert_eq!(hooks.text(&visible.name), "[redacted] Release Lead");

        let origin = ImportedFromDto {
            source: "Acme Claude".into(),
            external_id: "secret-thread-998877".into(),
            imported_at: "2026-12-26T00:00:00Z".into(),
        };
        let masked_origin = format_imported_origin(&hooks, &origin, true);
        assert!(!masked_origin.contains("secret-thread"));
        assert!(masked_origin.contains("[redacted]"));

        let unmasked_origin = format_imported_origin(&feature_slots::FeaturePrivacyHooks::default(), &origin, false);
        assert!(unmasked_origin.contains("secret-threa"));
    }

    #[test]
    fn privacy_dialog_helpers_mask_errors_confirm_subjects_and_hide_unknown_or_private_aliases() {
        let hooks = feature_slots::FeaturePrivacyHooks {
            hidden: |_chat, folder| folder.starts_with("/work/private"),
            mask_name: |_, _| "Folder 1".into(),
            mask_text: |t| t.replace("Acme", "[redacted]").replace("secret-box", "[box]"),
        };

        // Error masking removes sensitive project/mailbox names from host error strings.
        let masked_err = mask_error(&hooks, "cannot merge mailbox 'secret-box' in Acme");
        assert!(!masked_err.contains("Acme"));
        assert!(!masked_err.contains("secret-box"));
        assert!(masked_err.contains("[redacted]"));

        // Retire/Delete confirmation subject masking covers both agent name and mailbox.
        let (name_m, mb_m) = mask_confirm_subject(&hooks, "Acme Release Lead", Some("secret-box"));
        assert_eq!(name_m, "[redacted] Release Lead");
        assert_eq!(mb_m.as_deref(), Some("[box]"));

        // Privacy Mode alias filtering hides aliases with unknown OR private origins and masks visible ones.
        let aliases = vec![
            "pub-acme".to_owned(),
            "priv-alias".to_owned(),
            "unknown-origin".to_owned(),
        ];
        let origins = BTreeMap::from([
            ("pub-acme".to_owned(), "/work/public/repo".to_owned()),
            ("priv-alias".to_owned(), "/work/private/repo".to_owned()),
        ]);
        let visible_on = visible_aliases(&hooks, true, &aliases, &origins);
        assert_eq!(visible_on.len(), 1);
        assert_eq!(visible_on[0].0, "pub-acme");

        let visible_off = visible_aliases(&feature_slots::FeaturePrivacyHooks::default(), false, &aliases, &origins);
        assert_eq!(visible_off.len(), 3);

        assert!(privacy_edit_blocked_notice().contains("Privacy Mode"));
    }
}
