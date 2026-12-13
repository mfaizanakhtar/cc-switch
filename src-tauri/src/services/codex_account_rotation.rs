//! Codex account rotation.
//!
//! Codex stays on one stable official "anchor" card. The proxy validates the
//! client's anchor bearer, then swaps the upstream `Authorization` and
//! `chatgpt-account-id` to the selected serving account. Changing the serving
//! account never rewrites `auth.json` and never restarts Codex.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use tauri::{Emitter, Manager};

use crate::provider::Provider;
use crate::settings::{CodexAccountRotation, CodexRotationAccount};
use crate::store::AppState;

static SELECTED_ACCOUNT: Mutex<Option<String>> = Mutex::new(None);
static MANUAL_UNTIL: AtomicI64 = AtomicI64::new(0);
static LAST_REQUEST_AT: AtomicI64 = AtomicI64::new(0);
static LAST_HEARTBEAT_AT: AtomicI64 = AtomicI64::new(0);
static ACTIVE_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static STATUS: OnceLock<Mutex<RotationStatus>> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<RotationRuntime>> = OnceLock::new();

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn status_store() -> &'static Mutex<RotationStatus> {
    STATUS.get_or_init(|| Mutex::new(RotationStatus::default()))
}

fn runtime_store() -> &'static Mutex<RotationRuntime> {
    RUNTIME.get_or_init(|| Mutex::new(RotationRuntime::default()))
}

fn probe_overrides(now: i64) -> HashMap<String, i64> {
    let mut runtime = runtime_store()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    runtime.probe_overrides.retain(|_, until| now < *until);
    runtime.probe_overrides.clone()
}

/// Drops a manual probe override. The proxy calls this when the selected
/// serving account gets a real HTTP 429 from the Codex upstream.
pub fn clear_probe_override(account_id: &str) {
    let mut runtime = runtime_store()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if runtime.probe_overrides.remove(account_id).is_some() {
        log::info!("[CodexRotation] probe override cleared for {account_id}");
    }
}

/// The stable Codex card whose proxy requests use the rotation pool.
pub fn is_rotation_provider(provider: &Provider) -> bool {
    provider
        .meta
        .as_ref()
        .and_then(|meta| meta.codex_rotation_pool)
        .unwrap_or(false)
}

pub fn selected_account_id() -> Option<String> {
    SELECTED_ACCOUNT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub fn set_selected_account_id(account_id: Option<String>) {
    let mut guard = SELECTED_ACCOUNT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *guard = account_id;
}

/// Manual selection from the UI. The engine leaves it alone for the grace period.
pub fn set_manual_account(account_id: Option<String>, until_millis: i64) {
    set_selected_account_id(account_id);
    MANUAL_UNTIL.store(until_millis, Ordering::SeqCst);
}

pub fn manual_until() -> i64 {
    MANUAL_UNTIL.load(Ordering::SeqCst)
}

pub fn status() -> RotationStatus {
    status_store()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn update_status(update: impl FnOnce(&mut RotationStatus)) {
    let mut guard = status_store()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    update(&mut guard);
}

/// Marks a Codex request in flight. The last-request timestamp updates on both
/// edges so a long stream never looks idle.
pub struct ActivityGuard;

impl ActivityGuard {
    pub fn start() -> Self {
        ACTIVE_REQUESTS.fetch_add(1, Ordering::SeqCst);
        LAST_REQUEST_AT.store(now_millis(), Ordering::SeqCst);
        Self
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        LAST_REQUEST_AT.store(now_millis(), Ordering::SeqCst);
        ACTIVE_REQUESTS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[allow(dead_code)]
pub fn is_idle_for(seconds: u64) -> bool {
    if ACTIVE_REQUESTS.load(Ordering::SeqCst) != 0 {
        return false;
    }
    let last = LAST_REQUEST_AT.load(Ordering::SeqCst);
    last > 0 && now_millis().saturating_sub(last) >= (seconds as i64) * 1000
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageSnapshot {
    pub five_hour_used: Option<f64>,
    pub five_hour_reset: Option<i64>,
    pub weekly_used: Option<f64>,
    pub weekly_reset: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExhaustedUntil {
    pub five_hour: Option<i64>,
    pub weekly: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RotationRuntime {
    pub exhausted_until: HashMap<String, ExhaustedUntil>,
    pub reset_confirmations: HashMap<String, ResetConfirmation>,
    /// Accounts a manual probe proved usable, with the epoch-ms deadline.
    /// `/wham/usage` can stay at 100 after an OpenAI-side reset, so this is the
    /// one piece of evidence that outranks a blocked reading. Never persisted.
    pub probe_overrides: HashMap<String, i64>,
}

/// A successful manual probe keeps an account usable for this long.
#[cfg_attr(not(unix), allow(dead_code))]
const PROBE_OVERRIDE_TTL_MS: i64 = 15 * 60 * 1000;

#[cfg_attr(not(unix), allow(dead_code))]
const PROBE_AVAILABLE: &str = "available";
#[cfg_attr(not(unix), allow(dead_code))]
const PROBE_EXHAUSTED: &str = "exhausted";
#[cfg_attr(not(unix), allow(dead_code))]
const PROBE_AUTH: &str = "auth";
#[cfg_attr(not(unix), allow(dead_code))]
const PROBE_ERROR: &str = "error";

/// Classify one probe response. HTTP 200 is the only success signal; a limit
/// marker in the body counts as exhausted even when the status is not 429.
#[cfg_attr(not(unix), allow(dead_code))]
fn classify_probe(status: u16, body: &str) -> &'static str {
    if status == 200 {
        PROBE_AVAILABLE
    } else if status == 429 || body.contains("usage_limit_reached") {
        PROBE_EXHAUSTED
    } else if status == 401 || status == 403 {
        PROBE_AUTH
    } else {
        PROBE_ERROR
    }
}

/// Whether every window this account exposes is below its floor. A weekly-only
/// plan has no five-hour window, so that is healthy too.
fn reading_is_above_floors(account: &CodexRotationAccount, snapshot: &UsageSnapshot) -> bool {
    let five_hour_ok = match snapshot.five_hour_used {
        Some(used) => {
            used.is_finite()
                && (0.0..=100.0).contains(&used)
                && used < 100.0 - f64::from(account.five_hour_min_remaining)
        }
        None => snapshot.weekly_used.is_some(),
    };
    let weekly_ok = match snapshot.weekly_used {
        Some(used) => {
            used.is_finite()
                && (0.0..=100.0).contains(&used)
                && used < 100.0 - f64::from(account.weekly_min_remaining)
        }
        None => false,
    };
    five_hour_ok && weekly_ok
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResetConfirmation {
    pub five_hour: Option<i64>,
    pub weekly: Option<i64>,
}

// Only complete, successful readings can invalidate remembered exhaustion.
// Space confirmations apart so a repeated decision on one poll cannot suffice.
fn confirm_reset(until: &mut Option<i64>, first: &mut Option<i64>, used: f64, floor: u8, now: i64) {
    if until.is_some_and(|reset| now >= reset) {
        *until = None;
    }
    if until.is_none() || used >= 100.0 - f64::from(floor) {
        *first = None;
    } else if first.is_some_and(|seen| now.saturating_sub(seen) >= 5_000) {
        *until = None;
        *first = None;
    } else if first.is_none() {
        *first = Some(now);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RotationDecision {
    pub target: Option<String>,
    pub paused: bool,
    pub reason: String,
    pub next_reset: Option<i64>,
}

/// Pure policy: choose the highest-priority account whose remaining quota is
/// above both floors. Sticky exhaustion is stored in `runtime`.
pub fn choose_target(
    config: &CodexAccountRotation,
    usage: &HashMap<String, UsageSnapshot>,
    runtime: &mut RotationRuntime,
    now: i64,
) -> RotationDecision {
    // Reconcile every account before priority selection, including windows that
    // would otherwise be skipped because the five-hour window is blocked.
    runtime.probe_overrides.retain(|_, until| now < *until);
    for account in &config.accounts {
        // A fresh healthy reading no longer needs probe evidence.
        if let Some(snapshot) = usage.get(&account.account_id) {
            if reading_is_above_floors(account, snapshot) {
                runtime.probe_overrides.remove(&account.account_id);
            }
        }
        let complete = usage.get(&account.account_id).and_then(|snapshot| {
            let five = snapshot.five_hour_used?;
            let weekly = snapshot.weekly_used?;
            (five.is_finite()
                && weekly.is_finite()
                && (0.0..=100.0).contains(&five)
                && (0.0..=100.0).contains(&weekly))
            .then_some((five, weekly))
        });
        let Some((five, weekly)) = complete else {
            runtime.reset_confirmations.remove(&account.account_id);
            continue;
        };
        let exhausted = runtime
            .exhausted_until
            .entry(account.account_id.clone())
            .or_default();
        let confirmation = runtime
            .reset_confirmations
            .entry(account.account_id.clone())
            .or_default();
        confirm_reset(
            &mut exhausted.five_hour,
            &mut confirmation.five_hour,
            five,
            account.five_hour_min_remaining,
            now,
        );
        confirm_reset(
            &mut exhausted.weekly,
            &mut confirmation.weekly,
            weekly,
            account.weekly_min_remaining,
            now,
        );
    }
    let mut accounts: Vec<&CodexRotationAccount> = config.accounts.iter().collect();
    accounts.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.account_id.cmp(&right.account_id))
    });

    let mut next_reset: Option<i64> = None;

    for account in accounts {
        // A manual probe sent a real request successfully; that outranks usage
        // telemetry that may still report the pre-reset window.
        if runtime.probe_overrides.contains_key(&account.account_id) {
            return RotationDecision {
                target: Some(account.account_id.clone()),
                paused: false,
                reason: format!("probed available ({})", account.login),
                next_reset: None,
            };
        }
        let Some(snapshot) = usage.get(&account.account_id) else {
            continue;
        };
        let mut exhausted = runtime
            .exhausted_until
            .get(&account.account_id)
            .copied()
            .unwrap_or_default();
        let mut blocked = false;

        // 5-hour window.
        if let Some(until) = exhausted.five_hour {
            if now < until {
                blocked = true;
                next_reset = min_reset(next_reset, Some(until));
            } else {
                exhausted.five_hour = None;
            }
        }
        if !blocked {
            match snapshot.five_hour_used {
                Some(used) => {
                    let floor = 100.0 - f64::from(account.five_hour_min_remaining);
                    if used >= floor {
                        let until = snapshot.five_hour_reset.unwrap_or(now + 5 * 3600 * 1000);
                        exhausted.five_hour = Some(until);
                        blocked = true;
                        next_reset = min_reset(next_reset, Some(until));
                    }
                }
                // A weekly-only plan has no five-hour window. That is "not
                // applicable", not exhausted, as long as the same snapshot has
                // a weekly reading proving telemetry succeeded. With no
                // reading at all it stays a failure and we fail closed.
                None if snapshot.weekly_used.is_some() => {}
                None => blocked = true,
            }
        }

        // Weekly window.
        if !blocked {
            if let Some(until) = exhausted.weekly {
                if now < until {
                    blocked = true;
                    next_reset = min_reset(next_reset, Some(until));
                } else {
                    exhausted.weekly = None;
                }
            }
            if !blocked {
                match snapshot.weekly_used {
                    Some(used) => {
                        let floor = 100.0 - f64::from(account.weekly_min_remaining);
                        if used >= floor {
                            let until = snapshot.weekly_reset.unwrap_or(now + 7 * 24 * 3600 * 1000);
                            exhausted.weekly = Some(until);
                            blocked = true;
                            next_reset = min_reset(next_reset, Some(until));
                        }
                    }
                    None => blocked = true,
                }
            }
        }

        runtime
            .exhausted_until
            .insert(account.account_id.clone(), exhausted);
        if !blocked {
            return RotationDecision {
                target: Some(account.account_id.clone()),
                paused: false,
                reason: format!("selected priority {} ({})", account.priority, account.login),
                next_reset,
            };
        }
    }

    RotationDecision {
        target: None,
        paused: true,
        reason: "every account is at or below its remaining-quota floor".to_string(),
        next_reset,
    }
}

fn min_reset(current: Option<i64>, candidate: Option<i64>) -> Option<i64> {
    match (current, candidate) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RotationStatus {
    pub running: bool,
    pub enabled: bool,
    pub auto_paused: bool,
    pub manual_paused: bool,
    pub anchor_provider_id: Option<String>,
    pub anchor_login: Option<String>,
    pub selected_account_id: Option<String>,
    pub selected_login: Option<String>,
    pub next_reset: Option<i64>,
    pub last_decision_at: Option<i64>,
    pub last_switch_at: Option<i64>,
    pub last_heartbeat_at: Option<i64>,
    pub last_error: Option<String>,
    pub accounts: Vec<RotationAccountStatus>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RotationAccountStatus {
    pub account_id: String,
    pub login: String,
    pub priority: u8,
    pub five_hour_used: Option<f64>,
    pub five_hour_reset: Option<i64>,
    pub weekly_used: Option<f64>,
    pub weekly_reset: Option<i64>,
    pub five_hour_min_remaining: u8,
    pub weekly_min_remaining: u8,
    pub eligible: bool,
    pub reauth_required: bool,
    pub provider_id: Option<String>,
    /// Epoch ms until which a manual probe marks this account usable.
    pub probed_available_until: Option<i64>,
}

pub fn spawn(app: tauri::AppHandle) {
    LAST_REQUEST_AT.store(now_millis(), Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        update_status(|status| status.running = true);
        loop {
            let poll_seconds = match run_once(&app).await {
                Ok(seconds) => seconds,
                Err(error) => {
                    log::warn!("[CodexRotation] {error}");
                    update_status(|status| status.last_error = Some(error));
                    30
                }
            };
            tokio::time::sleep(Duration::from_secs(poll_seconds.max(5))).await;
        }
    });
}

pub(crate) async fn run_once(app: &tauri::AppHandle) -> Result<u64, String> {
    let settings = crate::settings::get_settings();
    let config = settings.codex_account_rotation;
    let poll_seconds = config.poll_seconds.max(5);
    let now = now_millis();

    if !config.enabled {
        update_status(|status| {
            status.enabled = false;
            status.auto_paused = false;
            status.manual_paused = config.manual_paused;
            status.last_error = None;
        });
        emit_status(app);
        return Ok(poll_seconds);
    }

    let state = app.state::<AppState>();
    let current_provider = crate::mode::current::provider_for(
        state.db.as_ref(),
        &crate::app_config::AppType::Codex,
        crate::mode::current::Purpose::Direct,
    )
    .map_err(|error| format!("读取 Codex 当前供应商失败: {error}"))?;
    let providers = state
        .db
        .get_all_providers("codex")
        .map_err(|error| format!("读取 Codex 供应商失败: {error}"))?;
    let anchor = providers
        .get(&config.anchor_provider_id)
        .filter(|provider| is_rotation_provider(provider));
    let Some(anchor) = anchor else {
        return Err("rotation anchor card is missing or not marked as a rotation pool".to_string());
    };
    let anchor_account_id = anchor
        .meta
        .as_ref()
        .and_then(|meta| meta.managed_account_id_for("codex_oauth"));
    let anchor_active = current_provider.as_deref() == Some(config.anchor_provider_id.as_str());
    if !anchor_active {
        update_status(|status| {
            status.enabled = true;
            status.auto_paused = true;
            status.manual_paused = config.manual_paused;
            status.anchor_provider_id = Some(config.anchor_provider_id.clone());
            status.anchor_login = None;
            status.last_error =
                Some("the rotation anchor card is not the active Codex provider".to_string());
            status.last_decision_at = Some(now);
        });
        emit_status(app);
        return Ok(poll_seconds);
    }

    let oauth_status = state.codex_oauth_manager.get_status().await;
    let oauth_accounts: HashMap<String, (String, bool)> = oauth_status
        .accounts
        .into_iter()
        .map(|account| (account.id, (account.login, account.reauth_required)))
        .collect();

    let anchor_login = anchor_account_id
        .as_ref()
        .and_then(|id| oauth_accounts.get(id).map(|(login, _)| login.clone()));

    let mut usage = HashMap::new();
    let mut account_statuses = Vec::new();
    let mut near_cap = false;
    for account in &config.accounts {
        let (login, reauth_required) = oauth_accounts
            .get(&account.account_id)
            .cloned()
            .unwrap_or_else(|| (account.login.clone(), true));
        let provider_id = exactly_one_provider(&providers, &account.account_id);
        let snapshot = match crate::commands::query_codex_oauth_quota_for(
            &state.codex_oauth_manager,
            &account.account_id,
        )
        .await
        {
            Ok(quota) => snapshot_from_quota(&quota),
            Err(error) => {
                log::warn!(
                    "[CodexRotation] quota unavailable for {}: {error}",
                    account.account_id
                );
                UsageSnapshot::default()
            }
        };
        if let Some(used) = snapshot.five_hour_used {
            if used
                >= 100.0
                    - f64::from(account.five_hour_min_remaining)
                    - f64::from(config.near_cap_margin)
            {
                near_cap = true;
            }
        }
        if let Some(used) = snapshot.weekly_used {
            if used
                >= 100.0
                    - f64::from(account.weekly_min_remaining)
                    - f64::from(config.near_cap_margin)
            {
                near_cap = true;
            }
        }
        let eligible = provider_id.is_some() && !reauth_required;
        account_statuses.push(RotationAccountStatus {
            account_id: account.account_id.clone(),
            login: login.clone(),
            priority: account.priority,
            five_hour_used: snapshot.five_hour_used,
            five_hour_reset: snapshot.five_hour_reset,
            weekly_used: snapshot.weekly_used,
            weekly_reset: snapshot.weekly_reset,
            five_hour_min_remaining: account.five_hour_min_remaining,
            weekly_min_remaining: account.weekly_min_remaining,
            eligible,
            reauth_required,
            provider_id,
            probed_available_until: None,
        });
        usage.insert(account.account_id.clone(), snapshot);
    }

    let manual_active = now < manual_until();
    let decision = if manual_active {
        RotationDecision {
            target: selected_account_id(),
            paused: false,
            reason: "manual selection".to_string(),
            next_reset: None,
        }
    } else {
        let mut runtime = runtime_store()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        choose_target(&config, &usage, &mut runtime, now)
    };

    if decision.paused {
        log::info!(
            "[CodexRotation] paused: {} (next reset {:?})",
            decision.reason,
            decision.next_reset
        );
    }

    let probed = probe_overrides(now_millis());
    for account in &mut account_statuses {
        account.probed_available_until = probed.get(&account.account_id).copied();
    }

    if config.manual_paused {
        update_status(|status| {
            status.enabled = true;
            status.auto_paused = false;
            status.manual_paused = true;
            status.anchor_provider_id = Some(config.anchor_provider_id.clone());
            status.anchor_login = anchor_login.clone();
            status.selected_account_id = selected_account_id();
            status.next_reset = decision.next_reset;
            status.last_decision_at = Some(now);
            status.accounts = account_statuses;
            status.last_error = None;
        });
        emit_status(app);
        return Ok(poll_seconds);
    }

    let previous = selected_account_id();
    if let Some(target) = decision.target.clone() {
        set_selected_account_id(Some(target.clone()));
        if previous.as_deref() != Some(target.as_str()) {
            log::info!("[CodexRotation] serving account -> {target}");
            update_status(|status| status.last_switch_at = Some(now));
        }
    }

    let selected = selected_account_id();
    let selected_login = selected.as_ref().and_then(|id| {
        account_statuses
            .iter()
            .find(|account| &account.account_id == id)
            .map(|account| account.login.clone())
    });

    maybe_heartbeat(&config, selected.as_deref(), decision.paused, now).await;

    update_status(|status| {
        status.enabled = true;
        status.auto_paused = decision.paused;
        status.manual_paused = config.manual_paused;
        status.anchor_provider_id = Some(config.anchor_provider_id.clone());
        status.anchor_login = anchor_login.clone();
        status.selected_account_id = selected;
        status.selected_login = selected_login;
        status.next_reset = decision.next_reset;
        status.last_decision_at = Some(now);
        status.accounts = account_statuses;
        status.last_error = None;
        status.last_heartbeat_at = (LAST_HEARTBEAT_AT.load(Ordering::SeqCst) > 0)
            .then(|| LAST_HEARTBEAT_AT.load(Ordering::SeqCst));
    });

    emit_status(app);

    Ok(if near_cap {
        config.fast_poll_seconds.max(5)
    } else {
        poll_seconds
    })
}

async fn maybe_heartbeat(
    config: &CodexAccountRotation,
    selected: Option<&str>,
    paused: bool,
    now: i64,
) {
    if !config.heartbeat.enabled || config.manual_paused || paused {
        return;
    }
    let Some(selected) = selected else { return };
    let Some(rule) = config
        .accounts
        .iter()
        .find(|account| account.account_id == selected)
    else {
        return;
    };
    if !rule.heartbeat_eligible {
        return;
    }
    if config.heartbeat.target != "preferred" && config.heartbeat.target != selected {
        return;
    }
    if !is_idle_for(config.heartbeat.idle_minutes.saturating_mul(60)) {
        return;
    }
    let last = LAST_HEARTBEAT_AT.load(Ordering::SeqCst);
    let repeat_ms = (config.heartbeat.repeat_minutes as i64) * 60 * 1000;
    if last > 0 && now.saturating_sub(last) < repeat_ms {
        return;
    }

    let cwd = std::path::PathBuf::from("/home/ai/workspaces/rotation-heartbeat");
    if let Err(error) = std::fs::create_dir_all(&cwd) {
        log::warn!("[CodexRotation] heartbeat workspace failed: {error}");
        return;
    }
    let codex = if std::path::Path::new("/usr/local/bin/codex").exists() {
        "/usr/local/bin/codex"
    } else {
        "codex"
    };
    let mut command = tokio::process::Command::new(codex);
    command
        .args([
            "exec",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--color",
            "never",
            "Reply with exactly OK",
        ])
        .current_dir(&cwd)
        .env("HOME", "/home/ai")
        .env("CODEX_HOME", "/home/ai/.codex")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    match tokio::time::timeout(Duration::from_secs(120), command.status()).await {
        Ok(Ok(status)) if status.success() => {
            LAST_HEARTBEAT_AT.store(now, Ordering::SeqCst);
            log::info!("[CodexRotation] heartbeat started a window for serving account {selected}");
        }
        Ok(Ok(status)) => {
            // Retry sooner than a full repeat interval after a failure.
            LAST_HEARTBEAT_AT.store(now - repeat_ms + 5 * 60 * 1000, Ordering::SeqCst);
            log::warn!("[CodexRotation] heartbeat exited with {status} for {selected}");
        }
        Ok(Err(error)) => {
            LAST_HEARTBEAT_AT.store(now - repeat_ms + 5 * 60 * 1000, Ordering::SeqCst);
            log::warn!("[CodexRotation] heartbeat could not start codex: {error}");
        }
        Err(_) => {
            LAST_HEARTBEAT_AT.store(now - repeat_ms + 5 * 60 * 1000, Ordering::SeqCst);
            log::warn!("[CodexRotation] heartbeat timed out for {selected}");
        }
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
const CODEX_PROBE_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
#[cfg_attr(not(unix), allow(dead_code))]
const CODEX_PROBE_TIMEOUT_SECS: u64 = 60;

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RotationProbeReport {
    pub account_id: String,
    pub login: String,
    pub classification: String,
    pub status_code: Option<u16>,
    pub detail: Option<String>,
    pub probed_available_until: Option<i64>,
    pub status: RotationStatus,
}

#[cfg_attr(not(unix), allow(dead_code))]
fn probe_detail(status: u16, body: &str) -> String {
    let snippet: String = body.trim().chars().take(240).collect();
    if snippet.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {snippet}")
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
fn set_status_probe_until(account_id: &str, until: Option<i64>) {
    update_status(|status| {
        if let Some(account) = status
            .accounts
            .iter_mut()
            .find(|account| account.account_id == account_id)
        {
            account.probed_available_until = until;
        }
    });
}

/// Manual probe: send one minimal real Codex request with this account's token
/// and turn a successful response into a short-lived rotation override. This is
/// the only path that creates an override, and it never persists one.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) async fn probe_account(
    app: &tauri::AppHandle,
    account_id: Option<&str>,
) -> Result<RotationProbeReport, String> {
    let config = crate::settings::get_settings().codex_account_rotation;
    if config.accounts.is_empty() {
        return Err("The rotation pool has no accounts".to_string());
    }
    let state = app.state::<AppState>();
    let oauth_status = state.codex_oauth_manager.get_status().await;
    let oauth_accounts: HashMap<String, (String, bool)> = oauth_status
        .accounts
        .into_iter()
        .map(|account| (account.id, (account.login, account.reauth_required)))
        .collect();
    let providers = state
        .db
        .get_all_providers("codex")
        .map_err(|error| format!("读取 Codex 供应商失败: {error}"))?;

    let requested = account_id.map(str::trim).filter(|id| !id.is_empty());
    let resolved = match requested {
        Some(id) => {
            if !config
                .accounts
                .iter()
                .any(|account| account.account_id == id)
            {
                return Err("That account is not in the rotation pool".to_string());
            }
            id.to_string()
        }
        None => selected_account_id()
            .filter(|id| {
                config
                    .accounts
                    .iter()
                    .any(|account| &account.account_id == id)
            })
            .or_else(|| {
                let mut candidates: Vec<&CodexRotationAccount> = config
                    .accounts
                    .iter()
                    .filter(|account| {
                        let reauth = oauth_accounts
                            .get(&account.account_id)
                            .map(|(_, reauth)| *reauth)
                            .unwrap_or(true);
                        !reauth && exactly_one_provider(&providers, &account.account_id).is_some()
                    })
                    .collect();
                candidates.sort_by(|left, right| {
                    left.priority
                        .cmp(&right.priority)
                        .then_with(|| left.account_id.cmp(&right.account_id))
                });
                candidates.first().map(|account| account.account_id.clone())
            })
            .ok_or_else(|| "No rotation account is available to probe".to_string())?,
    };

    let rule = config
        .accounts
        .iter()
        .find(|account| account.account_id == resolved)
        .ok_or_else(|| "That account is not in the rotation pool".to_string())?;
    let (login, reauth_required) = oauth_accounts
        .get(&resolved)
        .cloned()
        .unwrap_or_else(|| (rule.login.clone(), true));

    if reauth_required {
        clear_probe_override(&resolved);
        set_status_probe_until(&resolved, None);
        return Ok(RotationProbeReport {
            account_id: resolved,
            login,
            classification: PROBE_AUTH.to_string(),
            status_code: None,
            detail: Some("account requires re-authentication; probe skipped".to_string()),
            probed_available_until: None,
            status: status(),
        });
    }

    let token = match state
        .codex_oauth_manager
        .get_valid_token_for_account(&resolved)
        .await
    {
        Ok(token) => token,
        Err(error) => {
            clear_probe_override(&resolved);
            set_status_probe_until(&resolved, None);
            return Ok(RotationProbeReport {
                account_id: resolved,
                login,
                classification: PROBE_ERROR.to_string(),
                status_code: None,
                detail: Some(format!("Codex OAuth token unavailable: {error}")),
                probed_available_until: None,
                status: status(),
            });
        }
    };
    let workspace = match state
        .codex_oauth_manager
        .chatgpt_account_id_for_account(&resolved)
        .await
    {
        Ok(workspace) => workspace,
        Err(error) => {
            clear_probe_override(&resolved);
            set_status_probe_until(&resolved, None);
            return Ok(RotationProbeReport {
                account_id: resolved,
                login,
                classification: PROBE_ERROR.to_string(),
                status_code: None,
                detail: Some(format!("ChatGPT workspace unavailable: {error}")),
                probed_available_until: None,
                status: status(),
            });
        }
    };

    let response = crate::proxy::http_client::get()
        .post(CODEX_PROBE_URL)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", workspace)
        .header("User-Agent", "codex-cli")
        .header("Accept", "text/event-stream")
        .timeout(Duration::from_secs(CODEX_PROBE_TIMEOUT_SECS))
        .json(&json!({
            "model": "gpt-6.2-sol",
            // The Codex backend requires the Responses list form, not a bare string.
            "input": [{
                "role": "user",
                "content": [{"type": "input_text", "text": "Reply with exactly OK"}]
            }],
            "max_output_tokens": 16,
            "stream": true,
            "store": false
        }))
        .send()
        .await;

    let response = match response {
        Ok(response) => response,
        Err(error) => {
            clear_probe_override(&resolved);
            set_status_probe_until(&resolved, None);
            return Ok(RotationProbeReport {
                account_id: resolved,
                login,
                classification: PROBE_ERROR.to_string(),
                status_code: None,
                detail: Some(format!("probe request failed: {error}")),
                probed_available_until: None,
                status: status(),
            });
        }
    };

    let status_code = response.status().as_u16();
    let body = if status_code == 200 {
        String::new()
    } else {
        response.text().await.unwrap_or_default()
    };
    let classification = classify_probe(status_code, &body);
    let until = if classification == PROBE_AVAILABLE {
        Some(now_millis().saturating_add(PROBE_OVERRIDE_TTL_MS))
    } else {
        None
    };
    match until {
        Some(until) => {
            let mut runtime = runtime_store()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            runtime.probe_overrides.insert(resolved.clone(), until);
        }
        None => clear_probe_override(&resolved),
    }
    log::info!("[CodexRotation] probe {resolved}: {classification} (HTTP {status_code})");

    // Refresh selection and status immediately so the next request can use the
    // probe result. Manual pause still wins inside run_once.
    let _ = run_once(app).await;
    let probed_available_until = probe_overrides(now_millis()).get(&resolved).copied();
    set_status_probe_until(&resolved, probed_available_until);

    Ok(RotationProbeReport {
        account_id: resolved,
        login,
        classification: classification.to_string(),
        status_code: Some(status_code),
        detail: (status_code != 200).then(|| probe_detail(status_code, &body)),
        probed_available_until,
        status: status(),
    })
}

fn emit_status(app: &tauri::AppHandle) {
    if let Err(error) = app.emit("codex-rotation-status", status()) {
        log::debug!("[CodexRotation] emit failed: {error}");
    }
}

fn exactly_one_provider(
    providers: &indexmap::IndexMap<String, Provider>,
    account_id: &str,
) -> Option<String> {
    let mut matches = providers.values().filter(|provider| {
        provider
            .meta
            .as_ref()
            .and_then(|meta| meta.managed_account_id_for("codex_oauth"))
            .as_deref()
            == Some(account_id)
    });
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first.id.clone())
    }
}

fn snapshot_from_quota(quota: &crate::services::subscription::SubscriptionQuota) -> UsageSnapshot {
    let mut snapshot = UsageSnapshot::default();
    for tier in &quota.tiers {
        match tier.name.as_str() {
            crate::services::subscription::TIER_FIVE_HOUR => {
                snapshot.five_hour_used = Some(tier.utilization);
                snapshot.five_hour_reset = parse_reset(&tier.resets_at);
            }
            crate::services::subscription::TIER_SEVEN_DAY
            | crate::services::subscription::TIER_WEEKLY_LIMIT => {
                snapshot.weekly_used = Some(tier.utilization);
                snapshot.weekly_reset = parse_reset(&tier.resets_at);
            }
            _ => {}
        }
    }
    snapshot
}

fn parse_reset(value: &Option<String>) -> Option<i64> {
    value
        .as_deref()
        .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
        .map(|time| time.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, priority: u8, five: u8, weekly: u8) -> CodexRotationAccount {
        CodexRotationAccount {
            account_id: id.to_string(),
            login: format!("{id}@example.com"),
            priority,
            five_hour_min_remaining: five,
            weekly_min_remaining: weekly,
            heartbeat_eligible: false,
        }
    }

    fn config(accounts: Vec<CodexRotationAccount>) -> CodexAccountRotation {
        CodexAccountRotation {
            enabled: true,
            anchor_provider_id: "anchor".to_string(),
            accounts,
            ..Default::default()
        }
    }

    fn usage(five: f64, weekly: f64) -> UsageSnapshot {
        UsageSnapshot {
            five_hour_used: Some(five),
            five_hour_reset: Some(1_000_000),
            weekly_used: Some(weekly),
            weekly_reset: Some(2_000_000),
        }
    }

    fn weekly_only(weekly: f64) -> UsageSnapshot {
        UsageSnapshot {
            five_hour_used: None,
            five_hour_reset: None,
            weekly_used: Some(weekly),
            weekly_reset: Some(2_000_000),
        }
    }

    #[test]
    fn picks_highest_priority_eligible_account() {
        let config = config(vec![account("a", 1, 30, 20), account("b", 2, 5, 0)]);
        let mut usage_map = HashMap::new();
        usage_map.insert("a".to_string(), usage(10.0, 10.0));
        usage_map.insert("b".to_string(), usage(10.0, 10.0));
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &usage_map, &mut runtime, 0);
        assert_eq!(decision.target.as_deref(), Some("a"));
    }

    #[test]
    fn switches_when_remaining_floor_is_reached() {
        let config = config(vec![account("a", 1, 30, 20), account("b", 2, 5, 0)]);
        let mut usage_map = HashMap::new();
        usage_map.insert("a".to_string(), usage(70.0, 10.0));
        usage_map.insert("b".to_string(), usage(10.0, 10.0));
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &usage_map, &mut runtime, 0);
        assert_eq!(decision.target.as_deref(), Some("b"));
        assert!(runtime.exhausted_until.contains_key("a"));
    }

    #[test]
    fn sticky_until_reset() {
        let config = config(vec![account("a", 1, 30, 20), account("b", 2, 5, 0)]);
        let mut usage_map = HashMap::new();
        usage_map.insert("a".to_string(), usage(70.0, 10.0));
        usage_map.insert("b".to_string(), usage(10.0, 10.0));
        let mut runtime = RotationRuntime::default();
        assert_eq!(
            choose_target(&config, &usage_map, &mut runtime, 0)
                .target
                .as_deref(),
            Some("b")
        );
        // Still exhausted until the reset, even if the reading drops.
        usage_map.insert("a".to_string(), usage(0.0, 0.0));
        assert_eq!(
            choose_target(&config, &usage_map, &mut runtime, 500_000)
                .target
                .as_deref(),
            Some("b")
        );
        // After the reset, the preferred account returns.
        assert_eq!(
            choose_target(&config, &usage_map, &mut runtime, 1_000_001)
                .target
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn all_exhausted_pauses() {
        let config = config(vec![account("a", 1, 30, 20), account("b", 2, 5, 0)]);
        let mut usage_map = HashMap::new();
        usage_map.insert("a".to_string(), usage(100.0, 100.0));
        usage_map.insert("b".to_string(), usage(100.0, 100.0));
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &usage_map, &mut runtime, 0);
        assert!(decision.paused);
        assert!(decision.target.is_none());
        assert!(decision.next_reset.is_some());
    }

    #[test]
    fn unknown_usage_is_never_selected() {
        let config = config(vec![account("a", 1, 30, 20), account("b", 2, 5, 0)]);
        let mut usage_map = HashMap::new();
        usage_map.insert("b".to_string(), usage(10.0, 10.0));
        let mut runtime = RotationRuntime::default();
        assert_eq!(
            choose_target(&config, &usage_map, &mut runtime, 0)
                .target
                .as_deref(),
            Some("b")
        );
    }

    #[test]
    fn weekly_only_account_is_eligible_without_a_five_hour_window() {
        let config = config(vec![account("a", 1, 30, 20)]);
        let readings = HashMap::from([("a".to_string(), weekly_only(29.0))]);
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &readings, &mut runtime, 0);
        assert_eq!(decision.target.as_deref(), Some("a"));
        assert!(!decision.paused);
        assert_eq!(
            runtime
                .exhausted_until
                .get("a")
                .copied()
                .unwrap_or_default(),
            ExhaustedUntil::default()
        );
    }

    #[test]
    fn weekly_only_account_is_blocked_by_its_weekly_window() {
        let config = config(vec![account("a", 1, 30, 20)]);
        let readings = HashMap::from([("a".to_string(), weekly_only(90.0))]);
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &readings, &mut runtime, 0);
        assert!(decision.paused);
        assert!(decision.target.is_none());
        let exhausted = runtime.exhausted_until.get("a").copied().unwrap();
        assert_eq!(exhausted.five_hour, None);
        assert_eq!(exhausted.weekly, Some(2_000_000));
        assert_eq!(decision.next_reset, Some(2_000_000));
    }

    #[test]
    fn missing_five_hour_and_weekly_readings_are_still_blocked() {
        let config = config(vec![account("a", 1, 30, 20)]);
        let readings = HashMap::from([("a".to_string(), UsageSnapshot::default())]);
        let mut runtime = RotationRuntime::default();
        let decision = choose_target(&config, &readings, &mut runtime, 0);
        assert!(decision.paused);
        assert!(decision.target.is_none());
    }

    #[test]
    fn five_hour_readings_still_gate_eligibility() {
        let config = config(vec![account("a", 1, 30, 20)]);
        let mut runtime = RotationRuntime::default();
        let below_floor = HashMap::from([("a".to_string(), usage(10.0, 10.0))]);
        assert_eq!(
            choose_target(&config, &below_floor, &mut runtime, 0)
                .target
                .as_deref(),
            Some("a")
        );
        let at_floor = HashMap::from([("a".to_string(), usage(70.0, 10.0))]);
        let decision = choose_target(&config, &at_floor, &mut runtime, 0);
        assert!(decision.paused);
        assert!(decision.target.is_none());
        assert_eq!(
            runtime.exhausted_until.get("a").copied().unwrap().five_hour,
            Some(1_000_000)
        );
    }

    #[test]
    fn manual_reset_needs_two_complete_readings_and_recovers_before_old_reset() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let mut readings = HashMap::from([("a".to_string(), usage(100.0, 100.0))]);
        let mut runtime = RotationRuntime::default();
        assert!(choose_target(&config, &readings, &mut runtime, 0).paused);
        // A real manual reset may have no active window/reset timestamp yet.
        readings.insert(
            "a".to_string(),
            UsageSnapshot {
                five_hour_used: Some(0.0),
                weekly_used: Some(0.0),
                ..Default::default()
            },
        );
        assert!(choose_target(&config, &readings, &mut runtime, 30_000).paused);
        assert_eq!(
            choose_target(&config, &readings, &mut runtime, 60_000)
                .target
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn failed_or_partial_reading_breaks_reset_confirmation() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let mut readings = HashMap::from([("a".to_string(), usage(100.0, 100.0))]);
        let mut runtime = RotationRuntime::default();
        assert!(choose_target(&config, &readings, &mut runtime, 0).paused);
        readings.insert("a".to_string(), usage(0.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 30_000).paused);
        readings.insert("a".to_string(), UsageSnapshot::default());
        assert!(choose_target(&config, &readings, &mut runtime, 60_000).paused);
        readings.insert("a".to_string(), usage(0.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 90_000).paused);
        assert_eq!(
            choose_target(&config, &readings, &mut runtime, 120_000)
                .target
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn exhausted_reading_cancels_a_reset_candidate() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let mut readings = HashMap::from([("a".to_string(), usage(100.0, 0.0))]);
        let mut runtime = RotationRuntime::default();
        assert!(choose_target(&config, &readings, &mut runtime, 0).paused);
        readings.insert("a".to_string(), usage(0.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 30_000).paused);
        readings.insert("a".to_string(), usage(100.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 60_000).paused);
        readings.insert("a".to_string(), usage(0.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 90_000).paused);
        // A duplicate decision on the same reading must not count twice.
        assert!(choose_target(&config, &readings, &mut runtime, 90_000).paused);
        assert_eq!(
            choose_target(&config, &readings, &mut runtime, 120_000)
                .target
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn weekly_manual_reset_is_confirmed_independently() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let mut readings = HashMap::from([("a".to_string(), usage(0.0, 100.0))]);
        let mut runtime = RotationRuntime::default();
        assert!(choose_target(&config, &readings, &mut runtime, 0).paused);
        readings.insert("a".to_string(), usage(0.0, 0.0));
        assert!(choose_target(&config, &readings, &mut runtime, 30_000).paused);
        assert_eq!(
            choose_target(&config, &readings, &mut runtime, 60_000)
                .target
                .as_deref(),
            Some("a")
        );
    }

    #[test]
    fn valid_probe_override_selects_a_blocked_account() {
        let config = config(vec![account("a", 1, 5, 5), account("b", 2, 5, 5)]);
        let readings = HashMap::from([
            ("a".to_string(), usage(100.0, 100.0)),
            ("b".to_string(), usage(100.0, 100.0)),
        ]);
        let mut runtime = RotationRuntime::default();
        runtime.probe_overrides.insert("a".to_string(), 60_000);
        let decision = choose_target(&config, &readings, &mut runtime, 0);
        assert_eq!(decision.target.as_deref(), Some("a"));
        assert!(!decision.paused);
        assert!(decision.reason.contains("probed available"));
    }

    #[test]
    fn expired_probe_override_is_ignored_and_removed() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let readings = HashMap::from([("a".to_string(), usage(100.0, 100.0))]);
        let mut runtime = RotationRuntime::default();
        runtime.probe_overrides.insert("a".to_string(), 1_000);
        let decision = choose_target(&config, &readings, &mut runtime, 2_000);
        assert!(decision.paused);
        assert!(decision.target.is_none());
        assert!(!runtime.probe_overrides.contains_key("a"));
    }

    #[test]
    fn healthy_reading_clears_a_probe_override() {
        let config = config(vec![account("a", 1, 5, 5)]);
        let readings = HashMap::from([("a".to_string(), usage(10.0, 10.0))]);
        let mut runtime = RotationRuntime::default();
        runtime.probe_overrides.insert("a".to_string(), 60_000);
        let decision = choose_target(&config, &readings, &mut runtime, 0);
        assert_eq!(decision.target.as_deref(), Some("a"));
        assert!(!decision.reason.contains("probed available"));
        assert!(runtime.probe_overrides.is_empty());
    }

    #[test]
    fn probe_classification_matches_http_and_limit_markers() {
        assert_eq!(classify_probe(200, ""), PROBE_AVAILABLE);
        assert_eq!(classify_probe(429, ""), PROBE_EXHAUSTED);
        assert_eq!(
            classify_probe(400, r#"{"error":{"code":"usage_limit_reached"}}"#),
            PROBE_EXHAUSTED
        );
        assert_eq!(classify_probe(401, ""), PROBE_AUTH);
        assert_eq!(classify_probe(403, ""), PROBE_AUTH);
        assert_eq!(classify_probe(500, ""), PROBE_ERROR);
    }
}
