use std::sync::{Mutex, OnceLock};

pub mod manager;
pub mod policy;
pub mod quota;
pub mod store;
pub mod sync;
pub mod types;

use manager::now_millis;
pub use manager::{RouteError, RotationManager, SelectedRoute, UpstreamFailureKind};
pub use types::*;

use quota::QuotaFetchOutcome;

static MANAGER: OnceLock<Result<Mutex<RotationManager>, String>> = OnceLock::new();

fn with_manager<T>(
    action: impl FnOnce(&mut RotationManager) -> Result<T, String>,
) -> Result<T, String> {
    let cell = MANAGER.get_or_init(|| RotationManager::load_default().map(Mutex::new));
    match cell {
        Ok(mutex) => {
            let mut guard = mutex
                .lock()
                .map_err(|_| "OpenCode rotation lock poisoned".to_string())?;
            action(&mut guard)
        }
        Err(error) => Err(error.clone()),
    }
}

pub fn status() -> Result<RotationStatus, String> {
    with_manager(|manager| Ok(manager.status(now_millis())))
}

pub fn spawn() {
    tauri::async_runtime::spawn(async move {
        if let Err(error) = with_manager(|manager| {
            manager.reconcile_startup_sync();
            Ok(())
        }) {
            log::warn!("[OpenCodeRotation] startup config unavailable: {error}");
        }
        loop {
            let enabled = match with_manager(|manager| Ok(manager.enabled())) {
                Ok(enabled) => enabled,
                Err(error) => {
                    log::warn!("[OpenCodeRotation] {error}");
                    false
                }
            };
            if enabled {
                refresh_all_providers().await;
            }
            let delay = match with_manager(|manager| Ok(manager.poll_delay_seconds(now_millis())))
            {
                Ok(delay) => delay,
                Err(_) => 60,
            };
            tokio::time::sleep(std::time::Duration::from_secs(delay.max(1))).await;
        }
    });
}

pub async fn refresh_provider_quota(provider: ProviderId) -> Result<(), String> {
    let key = with_manager(|manager| Ok(manager.secret_key(provider)))?;
    if key.trim().is_empty() {
        let now = now_millis();
        with_manager(|manager| {
            manager.apply_quota_auth_error(
                provider,
                KeyState::Missing,
                format!("No API key configured for {}", provider.label()),
                now,
            );
            Ok(())
        })?;
        return Ok(());
    }
    let outcome = quota::fetch_provider_quota(provider, &key).await;
    let now = now_millis();
    with_manager(|manager| {
        match outcome {
            QuotaFetchOutcome::Success(snapshot) => {
                manager.apply_quota_success(provider, snapshot, now);
            }
            QuotaFetchOutcome::AuthError { state, message } => {
                manager.apply_quota_auth_error(provider, state, message, now);
            }
            QuotaFetchOutcome::Error(message) => {
                manager.apply_quota_error(provider, message, now);
            }
        }
        Ok(())
    })
}

async fn refresh_all_providers() {
    let keys = match with_manager(|manager| Ok(manager.keys_configured())) {
        Ok(keys) => keys,
        Err(error) => {
            log::warn!("[OpenCodeRotation] cannot load config for polling: {error}");
            return;
        }
    };
    for provider in keys {
        let _ = refresh_provider_quota(provider).await;
    }
}

pub async fn set_enabled(enabled: bool) -> Result<RotationStatus, String> {
    with_manager(|manager| manager.set_enabled(enabled))?;
    if enabled {
        let has_keys = with_manager(|manager| Ok(!manager.keys_configured().is_empty()))?;
        if has_keys {
            refresh_all_providers().await;
        }
    }
    status()
}

pub fn set_paused(paused: bool) -> Result<RotationStatus, String> {
    with_manager(|manager| manager.set_paused(paused))?;
    status()
}

pub fn set_floor(
    provider: &str,
    window: &str,
    percent: u8,
) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    let window = QuotaWindow::parse(window)?;
    with_manager(|manager| manager.set_floor(provider, window, percent))?;
    status()
}

pub fn set_provider_order(order: &[String]) -> Result<RotationStatus, String> {
    let parsed = order
        .iter()
        .map(|provider| ProviderId::parse(provider))
        .collect::<Result<Vec<_>, _>>()?;
    with_manager(|manager| manager.set_provider_order(parsed))?;
    status()
}

pub fn set_provider_lock(provider: Option<ProviderId>) -> Result<RotationStatus, String> {
    with_manager(|manager| manager.set_provider_lock(provider))?;
    status()
}

pub fn set_model_mode(alias: &str, mode: &str) -> Result<RotationStatus, String> {
    let mode = RouteMode::parse(mode)?;
    with_manager(|manager| manager.set_model_mode(alias, mode))?;
    status()
}

pub fn set_model_visible(alias: &str, visible: bool) -> Result<RotationStatus, String> {
    with_manager(|manager| manager.set_model_visible(alias, visible))?;
    status()
}

pub fn set_model_volume(
    provider: &str,
    alias: &str,
    monthly_usd: Option<f64>,
) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    with_manager(|manager| manager.set_model_volume(provider, alias, monthly_usd))?;
    status()
}

pub fn reset_model_volume(
    provider: &str,
    alias: &str,
) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    with_manager(|manager| manager.reset_model_volume(provider, alias))?;
    status()
}

pub fn update_model(
    alias: &str,
    display_name: &str,
    go_model_id: Option<String>,
    cmd_model_id: Option<String>,
) -> Result<RotationStatus, String> {
    with_manager(|manager| manager.update_model(alias, display_name, go_model_id, cmd_model_id))?;
    status()
}

pub async fn set_key(provider: &str, api_key: &str) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    with_manager(|manager| manager.save_secret_key(provider, api_key))?;
    refresh_provider_quota(provider).await?;
    status()
}

pub fn clear_key(provider: &str) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    with_manager(|manager| manager.clear_secret_key(provider))?;
    status()
}

pub async fn test_key(provider: &str) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    let has_key = with_manager(|manager| Ok(!manager.secret_key(provider).trim().is_empty()))?;
    if !has_key {
        return Err(format!("No API key configured for {}", provider.label()));
    }
    refresh_provider_quota(provider).await?;
    status()
}

pub async fn check_now() -> Result<RotationStatus, String> {
    refresh_all_providers().await;
    status()
}

pub async fn check_provider(provider: &str) -> Result<RotationStatus, String> {
    let provider = ProviderId::parse(provider)?;
    refresh_provider_quota(provider).await?;
    status()
}

pub fn provider_api_key(provider: ProviderId) -> Result<String, String> {
    let key = with_manager(|manager| Ok(manager.secret_key(provider)))?;
    if key.trim().is_empty() {
        return Err(format!("No API key configured for {}", provider.label()));
    }
    Ok(key)
}

pub fn sync_opencode() -> Result<RotationStatus, String> {
    with_manager(|manager| manager.sync_opencode())?;
    status()
}

pub fn remove_opencode() -> Result<RotationStatus, String> {
    with_manager(|manager| manager.remove_opencode())?;
    status()
}

pub fn models_for_listing() -> Result<Vec<ModelStatus>, String> {
    let status = status()?;
    let provider_lock = status.provider_lock;
    Ok(status
        .models
        .into_iter()
        .filter(|model| {
            model.visible
                && provider_lock.is_none_or(|locked| match locked {
                    ProviderId::OpencodeGo => model.go_model_id.is_some(),
                    ProviderId::CommandCode => model.cmd_model_id.is_some(),
                })
        })
        .collect())
}

pub fn resolve_route(
    alias: &str,
    excluded: &[ProviderId],
) -> Result<SelectedRoute, RouteError> {
    let now = now_millis();
    match with_manager(|manager| Ok(manager.resolve_route(alias, excluded, now))) {
        Ok(Ok(route)) => Ok(route),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(RouteError::Config(error)),
    }
}

pub fn mark_upstream_failure(
    provider: ProviderId,
    kind: UpstreamFailureKind,
    retry_after_seconds: Option<u64>,
) {
    let now = now_millis();
    let _ = with_manager(|manager| {
        manager.record_failure(provider, kind, retry_after_seconds, now);
        Ok(())
    });
    if kind == UpstreamFailureKind::RateLimit {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = refresh_provider_quota(provider).await;
            });
        }
    }
}
