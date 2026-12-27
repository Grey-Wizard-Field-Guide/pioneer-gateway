//! Settings › Advanced › Memory: Storage Health & Backup/Restore UI (`memory-backup-ui`).
//!
//! Rendered strictly behind the `memory-backup-ui` prototype flag. Communicates exclusively with
//! Pioneer Gateway's fixed 4-route proxy (`/api/memory/backup/*`, `/api/memory/storage-health`),
//! renders all server-provided strings strictly as plain text nodes masked via `safeshare`,
//! triggers Pioneer's Allow confirmation gate on destination changes, and provides a safe
//! guided offline CLI restore drawer (`pioneer restore '<snapshot-path>'`) with zero HTTP restore.

use dioxus::prelude::*;
use wire::{
    BackupSnapshot, MemoryBackupStatus, StorageHealth, StorageHealthResponse, StorageHealthWarning,
};

use super::confirm::ConfirmCtx;
use crate::safeshare;

/// Visual severity for a Storage Health warning banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSeverity {
    Critical,
    Warning,
}

/// Recommended user action for a Storage Health warning banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertAction {
    RunCleanup,
    RunCleanupWithDiskNote,
    CheckServices,
}

/// Classified UI presentation for one `storage_health.warnings[]` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertMeta {
    pub severity: AlertSeverity,
    pub title: &'static str,
    pub hint: &'static str,
    pub action: AlertAction,
}

/// Map all locked `storage_health.warnings[].code` values (plus defensive fallbacks) to
/// exact severity, plain-English title/copy, and recommended action.
pub fn classify_storage_warning(code: &str, severity: &str) -> AlertMeta {
    match code {
        "low_disk_space" => AlertMeta {
            severity: AlertSeverity::Critical,
            title: "Low disk space",
            hint: "Free disk space on the Memory volume or run cleanup to reclaim leftover files.",
            action: AlertAction::RunCleanupWithDiskNote,
        },
        "storage_hard_ceiling" => AlertMeta {
            severity: AlertSeverity::Critical,
            title: "Storage limit reached",
            hint: "Memory storage reached its ceiling. Free disk space and run cleanup now.",
            action: AlertAction::RunCleanupWithDiskNote,
        },
        "storage_bloat_ratio" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Storage bloat",
            hint: "On-disk size is significantly larger than live data. Run cleanup to reclaim leftover files.",
            action: AlertAction::RunCleanup,
        },
        "stale_restore_tag" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Leftover restore snapshot",
            hint: "An older safety restore tag is holding leftover files on disk. Run cleanup to release it.",
            action: AlertAction::RunCleanup,
        },
        "seaweedfs_garbage_backlog" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Leftover files waiting for cleanup",
            hint: "Deleted storage blocks are waiting to be compacted. Run cleanup to clear leftover files.",
            action: AlertAction::RunCleanup,
        },
        "catalog_parity_mismatch" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Catalog parity mismatch",
            hint: "Check Memory Services health — some tables are missing from the local catalog.",
            action: AlertAction::CheckServices,
        },
        "cleanup_failed" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Last cleanup failed",
            hint: "The previous cleanup pass did not finish cleanly. Retry cleanup to remove leftover files.",
            action: AlertAction::RunCleanup,
        },
        "orphan_bloat" => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Leftover files accumulating",
            hint: "Unreferenced leftover files are taking up space on disk. Run cleanup now.",
            action: AlertAction::RunCleanup,
        },
        _ if severity.eq_ignore_ascii_case("critical") => AlertMeta {
            severity: AlertSeverity::Critical,
            title: "Storage alert",
            hint: "Free disk space or run cleanup to reclaim leftover files.",
            action: AlertAction::RunCleanupWithDiskNote,
        },
        _ => AlertMeta {
            severity: AlertSeverity::Warning,
            title: "Storage warning",
            hint: "Run cleanup to clear leftover files and refresh storage health.",
            action: AlertAction::RunCleanup,
        },
    }
}

/// Strictly validate `snapshot.id` against `^[0-9]{4}-[0-9]{2}-[0-9]{2}(-[A-Za-z0-9][A-Za-z0-9._-]*)?$`.
pub fn is_valid_snapshot_id(id: &str) -> bool {
    let b = id.as_bytes();
    if b.len() < 10 {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| b[range].iter().all(u8::is_ascii_digit);
    if !(digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10)) {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    if b[10] != b'-' || b.len() == 11 {
        return false;
    }
    let suffix = &b[11..];
    if !suffix[0].is_ascii_alphanumeric() {
        return false;
    }
    suffix
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Return true if `s` contains ASCII control characters (including NUL and ESC) or Unicode BiDi overrides.
pub fn has_unsafe_control_or_bidi(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        u <= 0x1F
            || u == 0x7F
            || matches!(
                u,
                0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
            )
    })
}

/// POSIX single-quote escape (`'` -> `'\''`) wrapped in single quotes.
pub fn posix_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build the exact safe offline CLI restore command `pioneer restore '<snapshot-path>'`, or return
/// `None` if either `destination` or `snapshot_id` fails strict validation.
pub fn build_restore_command(destination: &str, snapshot_id: &str) -> Option<String> {
    if destination.is_empty()
        || !destination.starts_with('/')
        || has_unsafe_control_or_bidi(destination)
        || destination.split('/').any(|seg| seg == "..")
        || !is_valid_snapshot_id(snapshot_id)
    {
        return None;
    }
    let trimmed = destination.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let full = format!("{trimmed}/{snapshot_id}");
    Some(format!("pioneer restore {}", posix_single_quote(&full)))
}

/// Mask a snapshot ID for Privacy Mode: keeps the leading `YYYY-MM-DD` date intact and masks any
/// trailing custom suffix via `mask_fn`.
pub fn mask_snapshot_id_with(id: &str, mask_fn: impl Fn(&str) -> String) -> String {
    if id.len() > 11 && id.as_bytes()[10] == b'-' && is_valid_snapshot_id(id) {
        let date = &id[..10];
        let suffix = &id[11..];
        format!("{date}-{}", mask_fn(suffix))
    } else {
        mask_fn(id)
    }
}

/// Build the display string for the restore command (masked cleanly when Privacy Mode is ON).
pub fn display_restore_command_with(
    destination: &str,
    snapshot_id: &str,
    privacy_on: bool,
    mask_path_fn: impl Fn(&str) -> String,
    mask_text_fn: impl Fn(&str) -> String,
) -> Option<String> {
    let real = build_restore_command(destination, snapshot_id)?;
    if !privacy_on {
        return Some(real);
    }
    let masked_dest = mask_path_fn(destination.trim_end_matches('/'));
    let masked_id = mask_snapshot_id_with(snapshot_id, mask_text_fn);
    let masked_full = format!("{}/{}", masked_dest.trim_end_matches('/'), masked_id);
    Some(format!("pioneer restore {}", posix_single_quote(&masked_full)))
}

/// Format byte sizes in consistent decimal GB/MB units for Storage Health & Backup UI.
pub fn format_bytes_gb(bytes: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    const KB: f64 = 1_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Format free space (GiB reported by Datalake) consistently as `X.X GB free`.
pub fn format_free_gb(gib: f64) -> String {
    format!("{gib:.1} GB free")
}

/// Human-friendly phase label for live backup progress.
pub fn format_backup_phase(phase: Option<&str>) -> &'static str {
    match phase.map(str::trim) {
        Some("starting") => "Starting backup",
        Some("preparing" | "preflight") => "Checking destination and disk space",
        Some("pin") => "Pinning snapshot",
        Some("assets") => "Copying deduplicated attachments",
        Some("copying" | "exporting" | "tables") => "Copying Memory tables",
        Some("state") => "Saving Memory state",
        Some("verify" | "verifying" | "checksums") => "Verifying snapshot checksums",
        Some("verified") => "Snapshot verified",
        Some("publish") => "Publishing snapshot",
        Some("prune" | "finalizing" | "pruning" | "cleanup") => "Pruning old snapshots",
        Some(_) => "Backing up Memory",
        None => "Backing up Memory",
    }
}

/// Clear summary line for the Storage Health card.
pub fn format_storage_health_summary(sh: &StorageHealth) -> String {
    let tables = if sh.table_count == 1 {
        "1 table".to_owned()
    } else {
        format!("{} tables", sh.table_count)
    };
    let on_disk = format_bytes_gb(sh.total_bytes);
    let live = format_bytes_gb(sh.live_bytes);
    let mut parts = vec![
        tables,
        format!("{on_disk} on disk ({live} live, {:.2}x)", sh.bloat_ratio),
    ];
    if let Some(free) = sh.local_free_gib {
        parts.push(format_free_gb(free));
    }
    parts.join(" · ")
}

/// Clear last-backup receipt text (always unambiguous about "Never backed up" when none exists).
pub fn format_last_backup_line(status: &MemoryBackupStatus, mask_text: impl Fn(&str) -> String) -> (bool, String) {
    let Some(last) = status.effective_last() else {
        return (false, "Never backed up".to_owned());
    };
    if last.ok {
        let mut bits: Vec<String> = Vec::new();
        if let Some(id) = &last.snapshot_id {
            bits.push(mask_snapshot_id_with(id, &mask_text));
        } else if let Some(fin) = &last.finished {
            bits.push(fin.replace('T', " ").trim_end_matches('Z').to_owned());
        }
        if last.verified {
            bits.push("verified".into());
        }
        if let Some(sz) = last.size_bytes {
            bits.push(format_bytes_gb(sz));
        }
        if let Some(t) = last.tables {
            bits.push(format!("{t} tables"));
        }
        if let Some(sec) = last.seconds {
            bits.push(format!("{sec}s"));
        }
        (true, format!("Last backup: {}", bits.join(" · ")))
    } else {
        let err = last
            .error
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(mask_text)
            .unwrap_or_else(|| "Backup failed".into());
        (false, format!("Last backup failed: {err}"))
    }
}

/// Whether the amber non-POSIX permissions warning must be displayed.
pub fn should_show_non_posix_warning(status: &MemoryBackupStatus) -> bool {
    status.permissions_enforced == Some(false)
}

pub const NON_POSIX_WARNING_COPY: &str =
    "Backup drive does not enforce private file permissions. Anyone with access to this drive can read unencrypted snapshots.";

pub const UNENCRYPTED_COPY_NOTE: &str =
    "Full unencrypted snapshots of your Memory (Pioneer credential files excluded) to a local folder, USB drive, or NAS.";

pub const PRIVACY_COPY_DISABLED_NOTE: &str =
    "Turn off Privacy Mode to copy the full local restore command";

#[derive(Debug, Clone)]
struct HttpResult {
    status: u16,
    body: String,
}

#[cfg(target_arch = "wasm32")]
async fn gateway_fetch(method: &str, url: &str, json_body: Option<&str>) -> Result<HttpResult, String> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or_else(|| "Browser window unavailable.".to_owned())?;
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    let headers = web_sys::Headers::new().map_err(|_| "Could not build request headers.".to_owned())?;
    let _ = headers.set("Accept", "application/json");
    if let Some(body) = json_body {
        let _ = headers.set("Content-Type", "application/json");
        init.set_body(&JsValue::from_str(body));
    }
    init.set_headers(&headers);

    let req = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|_| "Could not build request.".to_owned())?;
    let resp_val = JsFuture::from(window.fetch_with_request(&req))
        .await
        .map_err(|_| "Could not reach Pioneer Gateway.".to_owned())?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| "Unexpected Gateway response.".to_owned())?;
    let status = resp.status();
    let text = match resp.text() {
        Ok(p) => JsFuture::from(p)
            .await
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    Ok(HttpResult { status, body: text })
}

#[cfg(not(target_arch = "wasm32"))]
async fn gateway_fetch(_method: &str, _url: &str, _json_body: Option<&str>) -> Result<HttpResult, String> {
    Err("HTTP fetch unavailable outside browser".into())
}

fn parse_err_message(body: &str, fallback: &str) -> (String, Option<String>, Option<u64>) {
    let val = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = val
        .as_ref()
        .and_then(|v| v.get("code").or_else(|| v.get("error")))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let retry_after = val
        .as_ref()
        .and_then(|v| v.get("retry_after_seconds").or_else(|| v.get("retry_after_s")))
        .and_then(|v| v.as_u64());
    let msg = val
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| fallback.to_owned());
    (msg, code, retry_after)
}

/// Combined Storage Health + Backup & Restore panel inside `Settings > Advanced > Memory`.
#[component]
pub fn MemoryBackupPanel(
    store_configured: bool,
    cleanup_running: bool,
    cleanup_ready: bool,
    on_run_cleanup: EventHandler<()>,
) -> Element {
    let confirm_ctx = try_use_context::<ConfirmCtx>();
    let open_ctx = try_consume_context::<super::open_box::OpenCtx>();
    let pane_ctx = try_consume_context::<super::PaneCtx>();
    let privacy_on = safeshare::on();
    // Subscribe to masker identity so masked renders update immediately when Safe-Share rules change.
    let _masker_key = safeshare::masker();

    let mut health_state = use_signal(|| None::<StorageHealthResponse>);
    let mut health_err = use_signal(|| None::<String>);
    let mut backup_state = use_signal(|| None::<MemoryBackupStatus>);
    let mut backup_err = use_signal(|| None::<String>);
    let mut backup_feedback = use_signal(|| None::<(bool, String)>);
    let mut backup_busy = use_signal(|| false);
    let mut schedule_busy = use_signal(|| false);
    let mut cooldown_secs = use_signal(|| 0u64);
    let mut cooldown_gen = use_signal(|| 0u64);
    let mut poll_gen = use_signal(|| 0u64);
    let mut initial_loaded = use_signal(|| false);

    // Inline destination editor state
    let mut editing_dest = use_signal(|| false);
    let mut browsing_dest = use_signal(|| false);
    let mut dest_draft = use_signal(String::new);
    let mut dest_saving = use_signal(|| false);
    let mut dest_notice = use_signal(|| None::<(bool, String)>);

    // Inline Guided Offline Restore drawer state (selected snapshot ID)
    let mut restore_open_id = use_signal(|| None::<String>);
    let mut copied_id = use_signal(|| None::<String>);

    // Track pending confirm IDs so we auto-refresh backup status when a held backup setting resolves.
    let mut prev_pending_count = use_signal(|| 0usize);

    // Stop active polling & countdown timers immediately on unmount.
    use_drop(move || {
        let next_poll = poll_gen.peek().wrapping_add(1);
        poll_gen.set(next_poll);
        let next_cd = cooldown_gen.peek().wrapping_add(1);
        cooldown_gen.set(next_cd);
    });

    // Helper to fetch both storage-health and backup/status.
    let fetch_all = move |force_health: bool| {
        spawn(async move {
            let health_url = if force_health {
                "/api/memory/storage-health?refresh=1"
            } else {
                "/api/memory/storage-health"
            };
            match gateway_fetch("GET", health_url, None).await {
                Ok(r) if r.status == 200 => {
                    if let Ok(parsed) = serde_json::from_str::<StorageHealthResponse>(&r.body) {
                        health_state.set(Some(parsed));
                        health_err.set(None);
                    }
                }
                Ok(r) => {
                    let (msg, _, _) = parse_err_message(&r.body, "Could not load storage health.");
                    health_err.set(Some(msg));
                }
                Err(e) => health_err.set(Some(e)),
            }

            match gateway_fetch("GET", "/api/memory/backup/status", None).await {
                Ok(r) if r.status == 200 => {
                    if let Ok(parsed) = serde_json::from_str::<MemoryBackupStatus>(&r.body) {
                        let running = parsed.running;
                        backup_state.set(Some(parsed));
                        backup_err.set(None);
                        if running {
                            let next = poll_gen.peek().wrapping_add(1);
                            poll_gen.set(next);
                        }
                    }
                }
                Ok(r) => {
                    let (msg, _, _) = parse_err_message(&r.body, "Could not load backup status.");
                    backup_err.set(Some(msg));
                }
                Err(e) => backup_err.set(Some(e)),
            }
        });
    };

    // Initial load when panel mounts and store is configured.
    use_effect(move || {
        if !store_configured || *initial_loaded.peek() {
            return;
        }
        initial_loaded.set(true);
        fetch_all(false);
    });

    // Re-fetch backup status whenever pending confirmation items resolve (e.g. user clicked Allow).
    use_effect(move || {
        let cur = confirm_ctx.map(|c| c.pending.read().len()).unwrap_or(0);
        let prev = *prev_pending_count.peek();
        prev_pending_count.set(cur);
        if store_configured && prev > cur {
            dest_notice.set(None);
            fetch_all(false);
        }
    });

    // Refresh storage health after cleanup completes.
    let mut prev_cleanup = use_signal(|| false);
    use_effect(move || {
        let prev = *prev_cleanup.peek();
        prev_cleanup.set(cleanup_running);
        if store_configured && prev && !cleanup_running {
            fetch_all(true);
        }
    });

    // Poll `GET /api/memory/backup/status` every 2s strictly while `running == true`.
    use_effect(move || {
        let epoch = poll_gen();
        if epoch == 0 {
            return;
        }
        spawn(async move {
            for _ in 0..900 {
                crate::clock::sleep_ms(2000).await;
                if *poll_gen.peek() != epoch {
                    return;
                }
                let Ok(r) = gateway_fetch("GET", "/api/memory/backup/status", None).await else {
                    return;
                };
                if *poll_gen.peek() != epoch {
                    return;
                }
                if r.status != 200 {
                    return;
                }
                let Ok(parsed) = serde_json::from_str::<MemoryBackupStatus>(&r.body) else {
                    return;
                };
                let still_running = parsed.running;
                backup_state.set(Some(parsed));
                if !still_running {
                    backup_feedback.set(None);
                    // Refresh storage health once backup settles.
                    if let Ok(hr) = gateway_fetch("GET", "/api/memory/storage-health?refresh=1", None).await {
                        if hr.status == 200 {
                            if let Ok(hp) = serde_json::from_str::<StorageHealthResponse>(&hr.body) {
                                health_state.set(Some(hp));
                            }
                        }
                    }
                    return;
                }
            }
        });
    });

    // Cooldown countdown ticker (1s) when `429 cooldown` is returned.
    use_effect(move || {
        let epoch = cooldown_gen();
        if epoch == 0 {
            return;
        }
        spawn(async move {
            loop {
                crate::clock::sleep_ms(1000).await;
                if *cooldown_gen.peek() != epoch {
                    return;
                }
                let cur = *cooldown_secs.peek();
                if cur <= 1 {
                    cooldown_secs.set(0);
                    return;
                }
                cooldown_secs.set(cur - 1);
            }
        });
    });

    let sh_opt = health_state().and_then(|r| if r.available { r.storage_health } else { None });
    let sh_unavailable = health_state().is_some_and(|r| !r.available);
    let bs = backup_state();
    let is_running = bs.as_ref().is_some_and(|b| b.running);
    let dest_opt = bs
        .as_ref()
        .and_then(|b| b.destination.clone())
        .filter(|s| !s.trim().is_empty());
    let dest_reachable = bs.as_ref().and_then(|b| b.destination_reachable);
    let can_backup_now = store_configured
        && !is_running
        && !backup_busy()
        && cooldown_secs() == 0
        && dest_opt.is_some()
        && dest_reachable != Some(false);

    rsx! {
        // ---- STORAGE HEALTH ----
        div { class: "text-[11px] font-semibold tracking-[.06em] uppercase text-faint mt-5 mb-2", "STORAGE HEALTH" }
        div {
            class: "storage-health-card settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-5 min-w-0 max-w-full",
            "data-section": "storage-health",
            if !store_configured {
                div { class: "px-4 py-3 text-[12px] text-faint", "Memory store is not configured on this instance." }
            } else if let Some(err) = health_err() {
                div { class: "px-4 py-3 text-[12px] text-yellow break-words", "{safeshare::m(&err)}" }
            } else if sh_unavailable {
                div { class: "px-4 py-3 text-[12px] text-faint", "Storage health metrics are not reported by this Memory service version." }
            } else if let Some(sh) = sh_opt {
                {
                    let has_critical = sh.status.eq_ignore_ascii_case("critical")
                        || sh.warnings.iter().any(|w| classify_storage_warning(&w.code, &w.severity).severity == AlertSeverity::Critical);
                    let has_warning = !has_critical
                        && (sh.status.eq_ignore_ascii_case("warning") || !sh.warnings.is_empty());
                    let (badge_label, badge_cls, badge_attr) = if has_critical {
                        ("Critical", "bg-red/15 text-red border-red/40", "critical")
                    } else if has_warning {
                        ("Attention", "bg-yellow/15 text-yellow border-yellow/40", "warning")
                    } else {
                        ("Healthy", "bg-green/15 text-green border-green/40", "healthy")
                    };
                    let summary = format_storage_health_summary(&sh);
                    rsx! {
                        div { class: "flex items-center justify-between gap-3 px-4 py-3 flex-wrap",
                            span { class: "storage-health-summary text-[12.5px] text-fg break-words", "{summary}" }
                            span {
                                class: "storage-health-badge inline-flex items-center h-6 px-2.5 rounded-full border text-[11px] font-medium shrink-0 {badge_cls}",
                                "data-status": "{badge_attr}",
                                "{badge_label}"
                            }
                        }
                        if let Some(err) = sh.error.as_deref().filter(|s| !s.is_empty()) {
                            div { class: "storage-health-error px-4 py-2.5 border-t border-raised text-[12px] text-yellow break-words",
                                "{safeshare::m(err)}"
                            }
                        }
                        if !sh.warnings.is_empty() {
                            div { class: "storage-health-warnings flex flex-col gap-2 px-4 pb-3 pt-1 border-t border-raised",
                                for (idx, w) in sh.warnings.iter().enumerate() {
                                    StorageAlertBanner {
                                        key: "warn-{idx}-{w.code}",
                                        warning: w.clone(),
                                        cleanup_running,
                                        cleanup_ready,
                                        on_run_cleanup,
                                    }
                                }
                            }
                        }
                        if !sh.stale_tags.is_empty() {
                            div { class: "px-4 py-2 border-t border-raised text-[11.5px] text-faint break-words",
                                "Leftover restore tags: "
                                {sh.stale_tags.iter().map(|t| safeshare::m(t)).collect::<Vec<_>>().join(", ")}
                            }
                        }
                        if !sh.missing_from_catalog.is_empty()
                            && !sh.warnings.iter().any(|w| w.code == "catalog_parity_mismatch")
                        {
                            div { class: "px-4 py-2 border-t border-raised text-[11.5px] text-yellow break-words",
                                "Missing from catalog: "
                                {sh.missing_from_catalog.iter().map(|t| safeshare::m(t)).collect::<Vec<_>>().join(", ")}
                            }
                        }
                    }
                }
            } else {
                div { class: "px-4 py-3 text-[12px] text-faint", "Checking storage health…" }
            }
        }

        // ---- BACKUP & RESTORE ----
        div { class: "text-[11px] font-semibold tracking-[.06em] uppercase text-faint mt-5 mb-2", "BACKUP & RESTORE" }
        div {
            class: "memory-backup-card settings-card rounded-[10px] border border-line bg-panel overflow-hidden mb-5 min-w-0 max-w-full",
            "data-section": "memory-backup",
            // Header row: honest copy + Back up now button
            div { class: "flex items-start justify-between gap-3 px-4 py-3 border-b border-raised flex-wrap",
                div { class: "flex flex-col gap-0.5 min-w-0 flex-1",
                    span { class: "text-[12.5px] font-medium text-fg-strong", "Local Memory backups" }
                    span { class: "memory-backup-copy text-[11.5px] text-faint leading-relaxed", "{UNENCRYPTED_COPY_NOTE}" }
                }
                button {
                    r#type: "button",
                    class: "memory-backup-now-btn h-7 px-3 rounded-[7px] border border-blue bg-blue/15 text-[12px] font-medium text-fg-strong hover:bg-blue/25 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                    disabled: !can_backup_now,
                    onclick: move |_| {
                        backup_busy.set(true);
                        backup_feedback.set(Some((true, "Starting backup…".to_owned())));
                        spawn(async move {
                            match gateway_fetch("POST", "/api/memory/backup/run", Some("{}")).await {
                                Ok(r) if r.status == 200 || r.status == 202 => {
                                    backup_busy.set(false);
                                    backup_feedback.set(Some((true, "Backup started…".to_owned())));
                                    fetch_all(false);
                                    let next = poll_gen.peek().wrapping_add(1);
                                    poll_gen.set(next);
                                }
                                Ok(r) if r.status == 409 => {
                                    backup_busy.set(false);
                                    let (msg, _, _) = parse_err_message(&r.body, "A backup is already running.");
                                    backup_feedback.set(Some((false, msg)));
                                    let next = poll_gen.peek().wrapping_add(1);
                                    poll_gen.set(next);
                                }
                                Ok(r) if r.status == 429 => {
                                    backup_busy.set(false);
                                    let (msg, _, retry) = parse_err_message(&r.body, "Please wait before starting another backup.");
                                    if let Some(secs) = retry.filter(|s| *s > 0) {
                                        cooldown_secs.set(secs);
                                        let next = cooldown_gen.peek().wrapping_add(1);
                                        cooldown_gen.set(next);
                                    }
                                    backup_feedback.set(Some((false, msg)));
                                }
                                Ok(r) => {
                                    backup_busy.set(false);
                                    let (msg, _, _) = parse_err_message(&r.body, "Could not start backup.");
                                    backup_feedback.set(Some((false, msg)));
                                }
                                Err(e) => {
                                    backup_busy.set(false);
                                    backup_feedback.set(Some((false, e)));
                                }
                            }
                        });
                    },
                    if is_running || backup_busy() {
                        "Backing up…"
                    } else if cooldown_secs() > 0 {
                        "Wait {cooldown_secs()}s"
                    } else {
                        "Back up now"
                    }
                }
            }

            if !store_configured {
                div { class: "px-4 py-3 text-[12px] text-faint", "Configure a local Memory store to enable backups." }
            } else if let Some(err) = backup_err() {
                div { class: "px-4 py-3 text-[12px] text-yellow break-words", "{safeshare::m(&err)}" }
            } else if let Some(status) = bs {
                // Live progress bar strictly while running == true
                if status.running {
                    {
                        let pct = status.effective_progress_pct();
                        let phase_label = format_backup_phase(status.effective_phase());
                        let detail_part = status
                            .effective_detail()
                            .map(|d| format!(" · {}", safeshare::m(d)))
                            .unwrap_or_default();
                        let tables_part = match (status.effective_tables_done(), status.effective_tables_total()) {
                            (Some(done), Some(total)) if total > 0 => format!(" ({done} of {total} tables)"),
                            _ => String::new(),
                        };
                        let extra_part = match (status.effective_bytes_written(), status.effective_elapsed_s()) {
                            (Some(bw), Some(el)) => format!(" · {} · {el}s", format_bytes_gb(bw)),
                            (Some(bw), None) => format!(" · {}", format_bytes_gb(bw)),
                            (None, Some(el)) => format!(" · {el}s"),
                            (None, None) => String::new(),
                        };
                        rsx! {
                            div {
                                class: "memory-backup-progress px-4 py-3 border-b border-raised bg-raised/40 flex flex-col gap-1.5",
                                "data-running": "yes",
                                "data-pct": "{pct}",
                                div { class: "flex items-center justify-between gap-2 text-[12px]",
                                    span { class: "text-fg-strong font-medium", "{pct}% · {phase_label}{tables_part}{detail_part}{extra_part}…" }
                                }
                                div { class: "w-full h-1.5 rounded-full bg-raised overflow-hidden",
                                    div {
                                        class: "h-full rounded-full bg-blue transition-all duration-300",
                                        style: "width: {pct}%",
                                    }
                                }
                            }
                        }
                    }
                }

                // Inline feedback (409 / 429 cooldown / error)
                if let Some((ok, msg)) = backup_feedback() {
                    div {
                        class: if ok {
                            "memory-backup-feedback px-4 py-2 border-b border-raised text-[12px] text-green break-words"
                        } else {
                            "memory-backup-feedback px-4 py-2 border-b border-raised text-[12px] text-yellow break-words"
                        },
                        "data-ok": if ok { "yes" } else { "no" },
                        if cooldown_secs() > 0 {
                            "{safeshare::m(&msg)} ({cooldown_secs()}s remaining)"
                        } else {
                            "{safeshare::m(&msg)}"
                        }
                    }
                }

                // Destination folder row
                div { class: "memory-backup-destination-row flex flex-col gap-2 px-4 py-3 border-b border-raised",
                    div { class: "flex items-center justify-between gap-3 flex-wrap",
                        div { class: "flex flex-col gap-0.5 min-w-0 flex-1",
                            span { class: "text-[12px] text-faint", "Destination folder" }
                            div { class: "flex items-center gap-2 flex-wrap min-w-0",
                                match &dest_opt {
                                    Some(dest) => rsx! {
                                        span {
                                            class: "memory-backup-dest-path font-mono text-[12px] text-fg-strong break-all",
                                            "{safeshare::path(dest, false)}"
                                        }
                                    },
                                    None => rsx! {
                                        span { class: "memory-backup-dest-path text-[12.5px] text-faint", "Not configured" }
                                    },
                                }
                                if let Some(free) = status.destination_free_gib {
                                    span { class: "memory-backup-dest-free text-[11.5px] text-faint shrink-0", "· {format_free_gb(free)}" }
                                }
                                if dest_opt.is_some() && status.destination_reachable == Some(false) {
                                    span {
                                        class: "memory-backup-dest-unreachable inline-flex items-center h-5 px-2 rounded-full border border-yellow/40 bg-yellow/15 text-yellow text-[11px] font-medium shrink-0",
                                        "Unreachable"
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "memory-backup-change-dest-btn h-7 px-3 rounded-[7px] border border-line2 bg-raised text-[12px] text-fg-strong hover:bg-hover disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                            disabled: privacy_on,
                            onclick: move |_| {
                                let open = !*editing_dest.peek();
                                if open {
                                    dest_draft.set(dest_opt.clone().unwrap_or_default());
                                    dest_notice.set(None);
                                } else {
                                    browsing_dest.set(false);
                                }
                                editing_dest.set(open);
                            },
                            if editing_dest() { "Cancel" } else { "Change…" }
                        }
                    }

                    if privacy_on {
                        span { class: "text-[11px] text-faint", "Turn off Privacy Mode to change the backup folder." }
                    }

                    // Inline destination editor (triggers Pioneer Allow confirmation gate on Save)
                    if editing_dest() && !privacy_on {
                        div { class: "memory-backup-dest-editor flex flex-col gap-2 pt-1",
                            div { class: "flex items-center gap-2 flex-wrap",
                                input {
                                    r#type: "text",
                                    class: "memory-backup-dest-input flex-1 min-w-[220px] h-8 px-2.5 rounded-[7px] border border-line2 bg-bg text-fg font-mono text-[12px] focus:outline-none focus:border-blue",
                                    placeholder: "/mnt/usb/pioneer-memory-backup",
                                    spellcheck: "false",
                                    value: "{dest_draft()}",
                                    oninput: move |e| dest_draft.set(e.value()),
                                }
                                if open_ctx.is_some() && pane_ctx.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "memory-backup-dest-browse-btn h-8 px-3 rounded-[7px] border border-line2 bg-raised text-[12px] text-fg-strong hover:bg-hover cursor-pointer shrink-0",
                                        onclick: move |_| browsing_dest.toggle(),
                                        if browsing_dest() { "Hide folders" } else { "Browse…" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "memory-backup-dest-save-btn h-8 px-3 rounded-[7px] border border-blue bg-blue/15 text-[12px] font-medium text-fg-strong hover:bg-blue/25 disabled:opacity-50 cursor-pointer shrink-0",
                                    disabled: dest_saving() || dest_draft().trim().is_empty(),
                                    onclick: move |_| {
                                        let candidate = dest_draft().trim().to_owned();
                                        if candidate.is_empty() {
                                            return;
                                        }
                                        dest_saving.set(true);
                                        dest_notice.set(None);
                                        browsing_dest.set(false);
                                        spawn(async move {
                                            let body = serde_json::json!({ "value": candidate }).to_string();
                                            match gateway_fetch("PUT", "/api/memory/backup/settings/backup.destination", Some(&body)).await {
                                                Ok(r) if r.status == 202 => {
                                                    dest_saving.set(false);
                                                    editing_dest.set(false);
                                                    dest_notice.set(Some((
                                                        true,
                                                        "Waiting for your Allow confirmation in the banner above.".to_owned(),
                                                    )));
                                                }
                                                Ok(r) if r.status == 200 => {
                                                    dest_saving.set(false);
                                                    editing_dest.set(false);
                                                    fetch_all(false);
                                                }
                                                Ok(r) => {
                                                    dest_saving.set(false);
                                                    let (msg, _, _) = parse_err_message(&r.body, "Could not update backup destination.");
                                                    dest_notice.set(Some((false, msg)));
                                                }
                                                Err(e) => {
                                                    dest_saving.set(false);
                                                    dest_notice.set(Some((false, e)));
                                                }
                                            }
                                        });
                                    },
                                    if dest_saving() { "Requesting…" } else { "Save folder" }
                                }
                            }
                            if browsing_dest() {
                                if let (Some(octx), Some(pctx)) = (open_ctx, pane_ctx) {
                                    div { class: "memory-backup-folder-browser rounded-[9px] border border-line2 bg-bg p-2.5 flex flex-col max-h-[340px] overflow-hidden",
                                        super::new_session_picker::FolderBrowser {
                                            registry: octx.registry,
                                            dirs: octx.dirs,
                                            on_intent: pctx.on_intent,
                                            on_pick: move |picked: String| {
                                                dest_draft.set(picked);
                                                browsing_dest.set(false);
                                            },
                                        }
                                    }
                                }
                            }
                            span { class: "text-[11px] text-faint", "Changing the backup folder requires clicking Allow in Pioneer's confirmation dialog." }
                        }
                    }

                    if let Some((ok, note)) = dest_notice() {
                        span {
                            class: if ok {
                                "memory-backup-dest-notice text-[11.5px] text-blue break-words"
                            } else {
                                "memory-backup-dest-notice text-[11.5px] text-yellow break-words"
                            },
                            "{safeshare::m(&note)}"
                        }
                    }

                    // Amber non-POSIX drive warning whenever permissions_enforced == Some(false)
                    if should_show_non_posix_warning(&status) {
                        div {
                            class: "memory-backup-non-posix-warning flex items-start gap-2 rounded-[8px] border border-yellow/40 bg-yellow/10 px-3 py-2 text-[12px] text-yellow leading-relaxed",
                            role: "status",
                            span { class: "font-semibold shrink-0", "Warning:" }
                            span { "{NON_POSIX_WARNING_COPY}" }
                        }
                    }
                }

                // Automatic schedule + retention + last backup receipt
                {
                    let sched = status.effective_schedule().to_owned();
                    let ret = status.effective_retention();
                    let (last_ok, last_line) = format_last_backup_line(&status, safeshare::m);
                    let sched_is_daily = sched == "daily";
                    rsx! {
                        div { class: "memory-backup-schedule-row flex flex-col gap-2 px-4 py-3 border-b border-raised",
                            div { class: "flex items-center justify-between gap-3 flex-wrap",
                                div { class: "flex flex-col gap-0.5 min-w-0",
                                    div { class: "flex items-center gap-2 flex-wrap",
                                        span { class: "text-[12.5px] font-medium text-fg-strong", "Automatic schedule" }
                                        span {
                                            class: if sched_is_daily {
                                                "memory-backup-schedule-pill inline-flex items-center h-5 px-2 rounded-full border border-green/40 bg-green/15 text-green text-[11px] font-medium"
                                            } else {
                                                "memory-backup-schedule-pill inline-flex items-center h-5 px-2 rounded-full border border-yellow/40 bg-yellow/15 text-yellow text-[11px] font-medium"
                                            },
                                            "data-schedule": "{sched}",
                                            if sched_is_daily { "Automatic schedule: Daily" } else { "Automatic schedule: Off" }
                                        }
                                    }
                                    span { class: "text-[11.5px] text-faint", "Retention: {ret.daily} daily · {ret.weekly} weekly" }
                                }
                                div {
                                    class: "memory-backup-schedule-toggle inline-flex rounded-[7px] border border-line2 bg-bg p-0.5 shrink-0",
                                    role: "radiogroup",
                                    "aria-label": "Automatic backup schedule",
                                    for (val, label) in [("off", "Off"), ("daily", "Daily")] {
                                        {
                                            let active = sched == val;
                                            let next_val = val.to_owned();
                                            rsx! {
                                                button {
                                                    key: "sched-{val}",
                                                    r#type: "button",
                                                    role: "radio",
                                                    "aria-checked": if active { "true" } else { "false" },
                                                    "data-schedule-option": "{val}",
                                                    class: if active {
                                                        "h-6 px-3 rounded-[5px] bg-raised text-fg-strong text-[12px] font-medium cursor-pointer"
                                                    } else {
                                                        "h-6 px-3 rounded-[5px] text-faint hover:text-fg text-[12px] cursor-pointer"
                                                    },
                                                    disabled: schedule_busy() || active,
                                                    onclick: move |_| {
                                                        let v = next_val.clone();
                                                        schedule_busy.set(true);
                                                        spawn(async move {
                                                            let body = serde_json::json!({ "value": v }).to_string();
                                                            match gateway_fetch("PUT", "/api/memory/backup/settings/backup.schedule", Some(&body)).await {
                                                                Ok(r) if r.status == 200 => {
                                                                    schedule_busy.set(false);
                                                                    fetch_all(false);
                                                                }
                                                                Ok(r) => {
                                                                    schedule_busy.set(false);
                                                                    let (msg, _, _) = parse_err_message(&r.body, "Could not update schedule.");
                                                                    backup_feedback.set(Some((false, msg)));
                                                                }
                                                                Err(e) => {
                                                                    schedule_busy.set(false);
                                                                    backup_feedback.set(Some((false, e)));
                                                                }
                                                            }
                                                        });
                                                    },
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                class: if last_ok {
                                    "memory-backup-last text-[11.5px] text-faint break-words"
                                } else if status.effective_last().is_none() {
                                    "memory-backup-last text-[11.5px] text-yellow break-words"
                                } else {
                                    "memory-backup-last text-[11.5px] text-red break-words"
                                },
                                "{last_line}"
                            }
                        }
                    }
                }

                // Recent snapshots + calm inline Guided Offline Restore drawer
                div { class: "memory-backup-snapshots flex flex-col",
                    div { class: "px-4 py-2.5 text-[11.5px] font-medium text-fg-dim border-b border-raised",
                        "Recent snapshots"
                    }
                    if status.snapshots.is_empty() {
                        div { class: "px-4 py-3 text-[12px] text-faint", "No snapshots recorded yet." }
                    } else {
                        for snap in status.snapshots.iter() {
                            SnapshotRow {
                                key: "snap-{snap.id}",
                                snap: snap.clone(),
                                destination: dest_opt.clone(),
                                drawer_open: restore_open_id().as_deref() == Some(snap.id.as_str()),
                                copied: copied_id().as_deref() == Some(snap.id.as_str()),
                                privacy_on,
                                on_toggle: move |id: String| {
                                    if restore_open_id().as_deref() == Some(id.as_str()) {
                                        restore_open_id.set(None);
                                    } else {
                                        restore_open_id.set(Some(id));
                                    }
                                },
                                on_close: move |_| restore_open_id.set(None),
                                on_copied: move |id: String| copied_id.set(Some(id)),
                            }
                        }
                    }
                }
            } else {
                div { class: "px-4 py-3 text-[12px] text-faint", "Loading backup status…" }
            }
        }
    }
}

#[component]
fn StorageAlertBanner(
    warning: StorageHealthWarning,
    cleanup_running: bool,
    cleanup_ready: bool,
    on_run_cleanup: EventHandler<()>,
) -> Element {
    let meta = classify_storage_warning(&warning.code, &warning.severity);
    let is_crit = meta.severity == AlertSeverity::Critical;
    let box_cls = if is_crit {
        "border-red/45 bg-red/10 text-red"
    } else {
        "border-yellow/45 bg-yellow/10 text-yellow"
    };
    let sev_attr = if is_crit { "critical" } else { "warning" };
    let msg = if warning.message.trim().is_empty() {
        meta.hint.to_owned()
    } else {
        safeshare::m(&warning.message)
    };
    let show_cleanup_btn = matches!(
        meta.action,
        AlertAction::RunCleanup | AlertAction::RunCleanupWithDiskNote
    );

    rsx! {
        div {
            class: "storage-health-alert flex items-start justify-between gap-3 rounded-[8px] border px-3 py-2.5 text-[12px] {box_cls}",
            "data-code": "{warning.code}",
            "data-severity": "{sev_attr}",
            div { class: "flex flex-col gap-0.5 min-w-0 flex-1",
                span { class: "font-semibold", "{meta.title}" }
                span { class: "text-fg break-words", "{msg}" }
                if !warning.message.trim().is_empty() {
                    span { class: "text-[11.5px] text-fg-dim break-words", "{meta.hint}" }
                }
            }
            if show_cleanup_btn {
                button {
                    r#type: "button",
                    class: "storage-alert-cleanup-btn h-7 px-3 rounded-[7px] border border-line2 bg-raised text-[11.5px] text-fg-strong hover:bg-hover disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                    disabled: !cleanup_ready || cleanup_running,
                    onclick: move |_| on_run_cleanup.call(()),
                    if cleanup_running { "Running…" } else { "Run cleanup now" }
                }
            }
        }
    }
}

#[component]
fn SnapshotRow(
    snap: BackupSnapshot,
    destination: Option<String>,
    drawer_open: bool,
    copied: bool,
    privacy_on: bool,
    on_toggle: EventHandler<String>,
    on_close: EventHandler<()>,
    on_copied: EventHandler<String>,
) -> Element {
    let shown_id = mask_snapshot_id_with(&snap.id, safeshare::m);
    let snap_id_toggle = snap.id.clone();
    let snap_id_copy = snap.id.clone();
    let real_cmd = destination
        .as_deref()
        .and_then(|d| build_restore_command(d, &snap.id));
    let shown_cmd = destination.as_deref().and_then(|d| {
        display_restore_command_with(
            d,
            &snap.id,
            privacy_on,
            |p| safeshare::path(p, false),
            safeshare::m,
        )
    });

    rsx! {
        div {
            class: "memory-snapshot-row flex flex-col border-b border-raised last:border-b-0",
            "data-snapshot-id": "{shown_id}",
            div { class: "flex items-center justify-between gap-3 px-4 py-2.5 flex-wrap",
                div { class: "flex items-center gap-2 flex-wrap min-w-0",
                    span { class: "font-mono text-[12px] text-fg-strong", "{shown_id}" }
                    span { class: "text-[11.5px] text-faint", "· {format_bytes_gb(snap.size_bytes)}" }
                    if snap.verified {
                        span { class: "inline-flex items-center h-5 px-2 rounded-full border border-green/40 bg-green/15 text-green text-[10.5px] font-medium", "Verified" }
                    }
                    if snap.pinned {
                        span { class: "inline-flex items-center h-5 px-2 rounded-full border border-blue/40 bg-blue/15 text-blue text-[10.5px] font-medium", "Pinned" }
                    }
                }
                button {
                    r#type: "button",
                    class: "memory-snapshot-restore-btn h-7 px-3 rounded-[7px] border border-line2 bg-raised text-[12px] text-fg-strong hover:bg-hover cursor-pointer shrink-0",
                    onclick: move |_| on_toggle.call(snap_id_toggle.clone()),
                    if drawer_open { "Hide restore" } else { "Restore…" }
                }
            }
            if drawer_open {
                div {
                    class: "memory-restore-drawer mx-4 mb-3 rounded-[8px] border border-line2 bg-bg/80 p-3.5 flex flex-col gap-2.5 text-[12px]",
                    "data-open": "yes",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "font-semibold text-fg-strong", "Guided offline restore" }
                        button {
                            r#type: "button",
                            class: "memory-restore-close-btn h-6 px-2.5 rounded-[6px] border border-line2 bg-raised text-[11.5px] text-fg-dim hover:text-fg cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            "Close"
                        }
                    }
                    span { class: "text-fg-dim leading-relaxed",
                        "Restoring runs offline from your terminal so a running Memory database is never overwritten live."
                    }
                    match (shown_cmd, real_cmd) {
                        (Some(display_cmd), Some(copy_cmd)) => rsx! {
                            div { class: "flex items-center gap-2 flex-wrap",
                                code {
                                    class: "memory-restore-cmd flex-1 min-w-[200px] px-2.5 py-1.5 rounded-[6px] border border-line2 bg-card font-mono text-[11.5px] text-fg-strong break-all select-all",
                                    "{display_cmd}"
                                }
                                button {
                                    r#type: "button",
                                    class: "memory-restore-copy-btn h-7 px-3 rounded-[7px] border border-blue bg-blue/15 text-[12px] font-medium text-fg-strong hover:bg-blue/25 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer shrink-0",
                                    disabled: privacy_on,
                                    onclick: move |_| {
                                        if privacy_on {
                                            return;
                                        }
                                        #[cfg(target_arch = "wasm32")]
                                        {
                                            if let Some(w) = web_sys::window() {
                                                let _ = w.navigator().clipboard().write_text(&copy_cmd);
                                            }
                                        }
                                        #[cfg(not(target_arch = "wasm32"))]
                                        let _ = &copy_cmd;
                                        on_copied.call(snap_id_copy.clone());
                                    },
                                    if copied { "Copied" } else { "Copy command" }
                                }
                            }
                            if privacy_on {
                                span { class: "memory-restore-privacy-note text-[11.5px] text-yellow", "{PRIVACY_COPY_DISABLED_NOTE}" }
                            }
                        },
                        _ => rsx! {
                            div { class: "memory-restore-unsafe-note text-[12px] text-yellow font-medium",
                                "Cannot build a safe command"
                            }
                        },
                    }
                    ol { class: "list-decimal pl-5 m-0 flex flex-col gap-1 text-[11.5px] text-faint leading-relaxed",
                        li { "Stops local Memory services cleanly so no live writes race with the restore." }
                        li { "Verifies MANIFEST.json and SHA256SUMS checksums before staging the snapshot." }
                        li { "Loads the snapshot beside your current Memory, checks it, then switches to it. Your current Memory is kept until you delete it (requires disk space for both copies)." }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_single_quote_and_restore_command_escaping() {
        assert_eq!(
            posix_single_quote("/mnt/usb/backups/2026-12-25"),
            "'/mnt/usb/backups/2026-12-25'"
        );
        assert_eq!(
            posix_single_quote("/mnt/Bob's USB/backup/2026-12-25"),
            "'/mnt/Bob'\\''s USB/backup/2026-12-25'"
        );
        assert_eq!(
            build_restore_command("/mnt/Bob's USB/backup/", "2026-12-25-daily"),
            Some("pioneer restore '/mnt/Bob'\\''s USB/backup/2026-12-25-daily'".into())
        );

        // Reject invalid snapshot IDs, relative paths, .. traversal, control/ESC, and BiDi overrides.
        assert_eq!(build_restore_command("/mnt/usb", "2026-12-25; rm -rf /"), None);
        assert_eq!(build_restore_command("/mnt/usb", "../2026-12-25"), None);
        assert_eq!(build_restore_command("/mnt/usb", "2026-12-25-"), None);
        assert_eq!(build_restore_command("relative/path", "2026-12-25"), None);
        assert_eq!(build_restore_command("/mnt/../etc", "2026-12-25"), None);
        assert_eq!(build_restore_command("/mnt/usb\x1b[31m", "2026-12-25"), None);
        assert_eq!(build_restore_command("/mnt/usb\u{202E}evil", "2026-12-25"), None);
    }

    #[test]
    fn all_six_locked_storage_health_warning_codes_and_defensive_codes_map_correctly() {
        for (code, expected_sev, expected_action) in [
            ("low_disk_space", AlertSeverity::Critical, AlertAction::RunCleanupWithDiskNote),
            ("storage_hard_ceiling", AlertSeverity::Critical, AlertAction::RunCleanupWithDiskNote),
            ("storage_bloat_ratio", AlertSeverity::Warning, AlertAction::RunCleanup),
            ("stale_restore_tag", AlertSeverity::Warning, AlertAction::RunCleanup),
            ("seaweedfs_garbage_backlog", AlertSeverity::Warning, AlertAction::RunCleanup),
            ("catalog_parity_mismatch", AlertSeverity::Warning, AlertAction::CheckServices),
            ("cleanup_failed", AlertSeverity::Warning, AlertAction::RunCleanup),
            ("orphan_bloat", AlertSeverity::Warning, AlertAction::RunCleanup),
        ] {
            let meta = classify_storage_warning(code, "warning");
            assert_eq!(meta.severity, expected_sev, "wrong severity for {code}");
            assert_eq!(meta.action, expected_action, "wrong action for {code}");
        }
        // Plain-English "leftover files" copy present for garbage/orphan/stale warnings.
        assert!(classify_storage_warning("stale_restore_tag", "warning").hint.contains("leftover files"));
        assert!(classify_storage_warning("seaweedfs_garbage_backlog", "warning").hint.contains("leftover files"));
        assert!(classify_storage_warning("orphan_bloat", "warning").hint.contains("leftover files"));
    }

    #[test]
    fn privacy_mode_masking_and_non_posix_warning() {
        let masked = display_restore_command_with(
            "/mnt/secret-nas/backups",
            "2026-12-25-clientx",
            true,
            |_| "/mnt/‹drive›/backups".into(),
            |s| s.replace("clientx", "‹name›"),
        )
        .unwrap();
        assert_eq!(masked, "pioneer restore '/mnt/‹drive›/backups/2026-12-25-‹name›'");
        assert!(!masked.contains("secret-nas"));
        assert!(!masked.contains("clientx"));

        let mut st = MemoryBackupStatus::default();
        assert!(!should_show_non_posix_warning(&st));
        st.permissions_enforced = Some(true);
        assert!(!should_show_non_posix_warning(&st));
        st.permissions_enforced = Some(false);
        assert!(should_show_non_posix_warning(&st));

        // Unmistakable "Never backed up" when last backup is absent.
        let (ok, line) = format_last_backup_line(&st, |s| s.to_owned());
        assert!(!ok);
        assert_eq!(line, "Never backed up");
    }

    #[test]
    fn real_datalake_progress_aliases_and_all_stages_deserialize_cleanly() {
        let raw = r#"{
            "running": true,
            "store_id": "pioneer-memory-test",
            "progress": {
                "stage": "tables",
                "percent": 69,
                "detail": "Exported 11/16 tables"
            },
            "last": {
                "ok": false,
                "error_code": "destination_other_store",
                "error": "Destination belongs to another store"
            }
        }"#;
        let parsed: MemoryBackupStatus = serde_json::from_str(raw).unwrap();
        assert!(parsed.running);
        assert_eq!(parsed.store_id.as_deref(), Some("pioneer-memory-test"));
        assert_eq!(parsed.effective_phase(), Some("tables"));
        assert_eq!(parsed.effective_progress_pct(), 69);
        assert_eq!(parsed.effective_detail(), Some("Exported 11/16 tables"));
        assert_eq!(
            parsed.effective_last().and_then(|l| l.error_code.as_deref()),
            Some("destination_other_store")
        );

        for stage in [
            "starting",
            "preflight",
            "pin",
            "assets",
            "tables",
            "state",
            "verify",
            "verified",
            "publish",
            "prune",
        ] {
            let label = format_backup_phase(Some(stage));
            assert_ne!(
                label, "Backing up Memory",
                "real Datalake stage '{stage}' should have an explicit human label"
            );
        }
    }

    #[test]
    fn real_datalake_storage_health_with_null_seaweedfs_metrics_deserializes() {
        let raw = r#"{
            "bloat_ratio": 1.0,
            "checked_at_unix": 1798242434,
            "error": null,
            "has_fresh_tag": false,
            "live_bytes": 3755161033,
            "local_free_gib": 225.8,
            "missing_from_catalog": ["raw"],
            "seaweedfs_garbage_bytes": null,
            "seaweedfs_max_volume_garbage_pct": null,
            "stale_tags": [],
            "status": "warning",
            "table_count": 16,
            "total_bytes": 3762822630,
            "warnings": [
                {
                    "code": "catalog_parity_mismatch",
                    "message": "1 table missing from storage catalog",
                    "severity": "warning"
                }
            ]
        }"#;
        let parsed: StorageHealth = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.status, "warning");
        assert_eq!(parsed.table_count, 16);
        assert_eq!(parsed.seaweedfs_garbage_bytes, None);
        assert_eq!(parsed.seaweedfs_max_volume_garbage_pct, None);
        assert_eq!(parsed.warnings.len(), 1);
        assert_eq!(parsed.warnings[0].code, "catalog_parity_mismatch");
    }
}
