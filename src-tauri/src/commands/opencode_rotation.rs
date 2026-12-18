use tauri::State;

use crate::services::opencode_api_rotation::{self, RotationStatus};
use crate::store::AppState;

async fn status_with_proxy(state: &AppState, mut status: RotationStatus) -> RotationStatus {
    status.proxy_running = state.proxy_service.is_running().await;
    status
}

async fn current_status(state: &AppState) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::status()?;
    Ok(status_with_proxy(state, status).await)
}

#[tauri::command]
pub async fn get_opencode_rotation_status(
    state: State<'_, AppState>,
) -> Result<RotationStatus, String> {
    current_status(state.inner()).await
}

#[tauri::command]
pub async fn opencode_rotation_set_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_enabled(enabled).await?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_paused(paused)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_check_now(
    state: State<'_, AppState>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::check_now().await?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_key(
    state: State<'_, AppState>,
    provider: String,
    api_key: String,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_key(&provider, &api_key).await?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_clear_key(
    state: State<'_, AppState>,
    provider: String,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::clear_key(&provider)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_test_key(
    state: State<'_, AppState>,
    provider: String,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::test_key(&provider).await?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_floor(
    state: State<'_, AppState>,
    provider: String,
    window: String,
    percent: u8,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_floor(&provider, &window, percent)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_provider_order(
    state: State<'_, AppState>,
    order: Vec<String>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_provider_order(&order)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_provider_lock(
    state: State<'_, AppState>,
    provider_lock: Option<String>,
) -> Result<RotationStatus, String> {
    let lock = match provider_lock.as_deref() {
        None | Some("auto") => None,
        Some(provider) => Some(opencode_api_rotation::ProviderId::parse(provider)?),
    };
    let status = opencode_api_rotation::set_provider_lock(lock)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_model_mode(
    state: State<'_, AppState>,
    alias: String,
    mode: String,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_model_mode(&alias, &mode)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_model_visible(
    state: State<'_, AppState>,
    alias: String,
    visible: bool,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_model_visible(&alias, visible)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_set_model_volume(
    state: State<'_, AppState>,
    provider: String,
    alias: String,
    monthly_usd: Option<f64>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::set_model_volume(&provider, &alias, monthly_usd)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_reset_model_volume(
    state: State<'_, AppState>,
    provider: String,
    alias: String,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::reset_model_volume(&provider, &alias)?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_update_model(
    state: State<'_, AppState>,
    alias: String,
    display_name: String,
    go_model_id: Option<String>,
    cmd_model_id: Option<String>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::update_model(
        &alias,
        &display_name,
        go_model_id,
        cmd_model_id,
    )?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_sync_opencode(
    state: State<'_, AppState>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::sync_opencode()?;
    Ok(status_with_proxy(state.inner(), status).await)
}

#[tauri::command]
pub async fn opencode_rotation_remove_opencode(
    state: State<'_, AppState>,
) -> Result<RotationStatus, String> {
    let status = opencode_api_rotation::remove_opencode()?;
    Ok(status_with_proxy(state.inner(), status).await)
}
