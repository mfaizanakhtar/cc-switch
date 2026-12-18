//! A small, local command channel for the running desktop app.
//!
//! The CLI never opens the credential store itself. The GUI process owns the
//! existing account, quota, and provider switch paths.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use tauri::Manager;

use crate::app_config::AppType;
use crate::services::ProviderService;
use crate::store::AppState;

fn socket_path() -> PathBuf {
    crate::config::get_app_config_dir().join("cli.sock")
}

fn live_codex_email() -> Option<String> {
    let auth = std::fs::read_to_string(crate::codex_config::get_codex_auth_path()).ok()?;
    let value: Value = serde_json::from_str(&auth).ok()?;
    let id_token = value.pointer("/tokens/id_token")?.as_str()?;
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("email")?.as_str().map(str::to_owned)
}

fn response(app: &tauri::AppHandle, request: &Value) -> Result<Value, String> {
    let state = app.state::<AppState>();
    match request.get("op").and_then(Value::as_str) {
        Some("accounts") => {
            let status = tauri::async_runtime::block_on(state.codex_oauth_manager.get_status());
            Ok(
                json!({"accounts": status.accounts.iter().map(|account| json!({
                "id": account.id,
                "login": account.login,
                "reauthRequired": account.reauth_required,
                "default": status.default_account_id.as_deref() == Some(account.id.as_str())
            })).collect::<Vec<_>>() }),
            )
        }
        Some("providers") => {
            let providers = state
                .db
                .get_all_providers("codex")
                .map_err(|e| e.to_string())?;
            let current = crate::mode::current::provider_for(
                state.db.as_ref(),
                &AppType::Codex,
                crate::mode::current::Purpose::Direct,
            )
            .map_err(|e| e.to_string())?;
            let mode = crate::mode::current::mode_state(&AppType::Codex);
            let in_use = crate::mode::current::provider_for(
                state.db.as_ref(),
                &AppType::Codex,
                crate::mode::current::Purpose::InUse,
            )
            .map_err(|_| "Cannot read active provider".to_string())?;
            Ok(
                json!({"mode": if mode.is_proxy() { "routing" } else { "direct" }, "liveCodexLogin": live_codex_email(), "providers": providers.values().map(|provider| json!({
                "id": provider.id,
                "name": provider.name,
                "accountId": provider.meta.as_ref().and_then(|meta| meta.managed_account_id_for("codex_oauth")),
                "active": in_use.as_deref() == Some(provider.id.as_str()),
                "directDefault": current.as_deref() == Some(provider.id.as_str())
            })).collect::<Vec<_>>() }),
            )
        }
        Some("use") => {
            let id = request
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| "A provider ID is required".to_string())?;
            ProviderService::switch(state.inner(), AppType::Codex, id)
                .map_err(|_| "Provider switch failed; inspect CC Switch UI".to_string())?;
            Ok(json!({"selected": id}))
        }
        Some("limits") => {
            let status = tauri::async_runtime::block_on(state.codex_oauth_manager.get_status());
            let mut accounts = Vec::with_capacity(status.accounts.len());
            for account in status.accounts {
                let result =
                    tauri::async_runtime::block_on(crate::commands::query_codex_oauth_quota_for(
                        &state.codex_oauth_manager,
                        &account.id,
                    ));
                let limits = match result {
                    Ok(quota) => json!({
                        "available": quota.success,
                        "windows": quota.tiers.iter().map(|tier| json!({
                            "name": tier.name,
                            "usedPercent": tier.utilization,
                            "resetsAt": tier.resets_at
                        })).collect::<Vec<_>>()
                    }),
                    Err(_) => json!({"available": false, "windows": []}),
                };
                accounts.push(json!({"id": account.id, "login": account.login, "limits": limits}));
            }
            Ok(json!({"accounts": accounts}))
        }
        Some("rotation-status") => {
            Ok(json!({"status": crate::services::codex_account_rotation::status()}))
        }
        Some("rotation-select") => {
            let id = request
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| "A rotation account ID is required".to_string())?;
            let settings = crate::settings::get_settings();
            if !settings
                .codex_account_rotation
                .accounts
                .iter()
                .any(|account| account.account_id == id)
            {
                return Err("That account is not in the rotation pool".to_string());
            }
            let until = now_millis()
                + (settings.codex_account_rotation.manual_override_seconds as i64) * 1000;
            crate::services::codex_account_rotation::set_manual_account(
                Some(id.to_string()),
                until,
            );
            let _ = tauri::async_runtime::block_on(
                crate::services::codex_account_rotation::run_once(app),
            );
            Ok(json!({"status": crate::services::codex_account_rotation::status()}))
        }
        Some("rotation-probe") => {
            let id = match request.get("id") {
                Some(value) => Some(
                    value
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty() && id.len() <= 128)
                        .ok_or_else(|| "A rotation account ID is required".to_string())?,
                ),
                None => None,
            };
            let report = tauri::async_runtime::block_on(
                crate::services::codex_account_rotation::probe_account(app, id),
            )?;
            serde_json::to_value(report).map_err(|error| error.to_string())
        }
        Some("rotation-pause") | Some("rotation-resume") => {
            let paused = request.get("op").and_then(Value::as_str) == Some("rotation-pause");
            let mut settings = crate::settings::get_settings();
            settings.codex_account_rotation.manual_paused = paused;
            crate::settings::update_settings(settings).map_err(|error| error.to_string())?;
            let _ = tauri::async_runtime::block_on(
                crate::services::codex_account_rotation::run_once(app),
            );
            Ok(json!({"status": crate::services::codex_account_rotation::status()}))
        }
        Some("api-rotation") => api_rotation_response(app, request),
        _ => Err("Unsupported command".to_string()),
    }
}

fn request_text<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing '{key}' field"))
}

fn api_rotation_response(app: &tauri::AppHandle, request: &Value) -> Result<Value, String> {
    use crate::services::opencode_api_rotation;

    let state = app.state::<AppState>();
    let finish_status = |mut status: opencode_api_rotation::RotationStatus| -> Result<Value, String> {
        status.proxy_running =
            tauri::async_runtime::block_on(state.proxy_service.is_running());
        serde_json::to_value(status).map_err(|error| error.to_string())
    };
    let action = request_text(request, "action")?;
    match action {
        "status" => finish_status(opencode_api_rotation::status()?),
        "check" => {
            let status = match request.get("provider").and_then(Value::as_str) {
                Some(provider) => tauri::async_runtime::block_on(
                    opencode_api_rotation::check_provider(provider),
                )?,
                None => tauri::async_runtime::block_on(opencode_api_rotation::check_now())?,
            };
            finish_status(status)
        }
        "enable" => {
            let status = tauri::async_runtime::block_on(opencode_api_rotation::set_enabled(true))?;
            finish_status(status)
        }
        "disable" => {
            let status =
                tauri::async_runtime::block_on(opencode_api_rotation::set_enabled(false))?;
            finish_status(status)
        }
        "pause" => finish_status(opencode_api_rotation::set_paused(true)?),
        "resume" => finish_status(opencode_api_rotation::set_paused(false)?),
        "key-set" => {
            let provider = request_text(request, "provider")?;
            let key = request_text(request, "key")?;
            let status = tauri::async_runtime::block_on(opencode_api_rotation::set_key(
                provider, key,
            ))?;
            finish_status(status)
        }
        "key-clear" => {
            let provider = request_text(request, "provider")?;
            finish_status(opencode_api_rotation::clear_key(provider)?)
        }
        "key-test" => {
            let provider = request_text(request, "provider")?;
            let status =
                tauri::async_runtime::block_on(opencode_api_rotation::test_key(provider))?;
            finish_status(status)
        }
        "floor-set" => {
            let provider = request_text(request, "provider")?;
            let window = request_text(request, "window")?;
            let percent_u64 = request
                .get("percent")
                .and_then(Value::as_u64)
                .ok_or_else(|| "Missing 'percent' field".to_string())?;
            let percent = u8::try_from(percent_u64)
                .map_err(|_| "Floor percent must be between 0 and 99".to_string())?;
            if percent > 99 {
                return Err("Floor percent must be between 0 and 99".to_string());
            }
            finish_status(opencode_api_rotation::set_floor(
                provider, window, percent,
            )?)
        }
        "priority-set" => {
            let order = request
                .get("order")
                .and_then(Value::as_array)
                .ok_or_else(|| "Missing 'order' field".to_string())?
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "Provider order values must be strings".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            finish_status(opencode_api_rotation::set_provider_order(&order)?)
        }
        "provider-lock-set" => {
            let lock = match request.get("provider") {
                Some(Value::Null) | None => None,
                Some(Value::String(value)) if value == "auto" => None,
                Some(Value::String(value)) => {
                    Some(opencode_api_rotation::ProviderId::parse(value)?)
                }
                _ => {
                    return Err(
                        "Provider lock must be 'auto', 'opencode-go', or 'command-code'"
                            .to_string(),
                    )
                }
            };
            finish_status(opencode_api_rotation::set_provider_lock(lock)?)
        }
        "volume-list" => {
            let status = opencode_api_rotation::status()?;
            let models: Vec<Value> = status
                .models
                .into_iter()
                .map(|model| {
                    json!({
                        "alias": model.alias,
                        "goMonthlyUsd": model.go_monthly_usd,
                        "cmdMonthlyUsd": model.cmd_monthly_usd,
                        "builtin": model.builtin
                    })
                })
                .collect();
            Ok(json!({"models": models}))
        }
        "volume-set" => {
            let provider = request_text(request, "provider")?;
            let alias = request_text(request, "alias")?;
            let monthly_usd = request
                .get("monthlyUsd")
                .and_then(Value::as_f64)
                .ok_or_else(|| "Missing 'monthlyUsd' field".to_string())?;
            let status = opencode_api_rotation::set_model_volume(
                provider,
                alias,
                Some(monthly_usd),
            )?;
            finish_status(status)
        }
        "volume-reset" => {
            let provider = request_text(request, "provider")?;
            let alias = request_text(request, "alias")?;
            finish_status(opencode_api_rotation::reset_model_volume(provider, alias)?)
        }
        "model-list" => {
            let filter = request
                .get("filter")
                .and_then(Value::as_str)
                .unwrap_or("all");
            let status = opencode_api_rotation::status()?;
            let models: Vec<opencode_api_rotation::ModelStatus> = status
                .models
                .into_iter()
                .filter(|model| match filter {
                    "shared" => {
                        model.go_model_id.is_some() && model.cmd_model_id.is_some()
                    }
                    "cmd-only" => {
                        model.cmd_model_id.is_some() && model.go_model_id.is_none()
                    }
                    "go-only" => {
                        model.go_model_id.is_some() && model.cmd_model_id.is_none()
                    }
                    _ => true,
                })
                .collect();
            Ok(json!({"filter": filter, "models": models}))
        }
        "model-show" => {
            let alias = request_text(request, "alias")?;
            let status = opencode_api_rotation::status()?;
            let model = status
                .models
                .into_iter()
                .find(|model| model.alias == alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            serde_json::to_value(model).map_err(|error| error.to_string())
        }
        "model-mode-set" => {
            let alias = request_text(request, "alias")?;
            let mode = request_text(request, "mode")?;
            finish_status(opencode_api_rotation::set_model_mode(alias, mode)?)
        }
        "model-visible-set" => {
            let alias = request_text(request, "alias")?;
            let visible = request
                .get("visible")
                .and_then(Value::as_bool)
                .ok_or_else(|| "Missing 'visible' field".to_string())?;
            finish_status(opencode_api_rotation::set_model_visible(alias, visible)?)
        }
        "sync" => finish_status(opencode_api_rotation::sync_opencode()?),
        "remove-opencode" => finish_status(opencode_api_rotation::remove_opencode()?),
        _ => Err("Unsupported api-rotation action".to_string()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ApiRotationCliRequest {
    Ready(Value),
    KeySet { provider: String },
}

fn is_rotation_provider(value: &str) -> bool {
    matches!(value, "opencode-go" | "command-code")
}

fn is_rotation_mode(value: &str) -> bool {
    matches!(
        value,
        "auto" | "go-first" | "cmd-first" | "go-only" | "cmd-only"
    )
}

fn is_rotation_window(value: &str) -> bool {
    matches!(value, "five-hour" | "weekly" | "monthly")
}

fn api_rotation_ready(payload: Value) -> Result<ApiRotationCliRequest, String> {
    let Value::Object(mut map) = payload else {
        return Err("Invalid api-rotation command".to_string());
    };
    map.insert("op".to_string(), json!("api-rotation"));
    Ok(ApiRotationCliRequest::Ready(Value::Object(map)))
}

const API_ROTATION_USAGE: &str = "Usage: cc-switch api-rotation status|check [provider]|enable|disable|pause|resume|key set <provider> --stdin|key clear <provider>|key test <provider>|floor set <provider> <five-hour|weekly|monthly> <0-99>|priority set <provider> <provider>|provider lock set <auto|opencode-go|command-code>|volume list|volume set <provider> <alias> <usd>|volume reset <provider> <alias>|model list [--all|--shared|--cmd-only|--go-only]|model show <alias>|model mode set <alias> <mode>|model visible set <alias> <true|false>|sync|remove-opencode";

fn nonempty_alias(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err("Model alias cannot be empty".to_string());
    }
    Ok(value.to_string())
}

pub(crate) fn parse_api_rotation_args(
    args: &[String],
) -> Result<ApiRotationCliRequest, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => api_rotation_ready(json!({"action": "status"})),
        ["check"] => api_rotation_ready(json!({"action": "check"})),
        ["check", provider] if is_rotation_provider(provider) => {
            api_rotation_ready(json!({"action": "check", "provider": provider}))
        }
        ["enable"] => api_rotation_ready(json!({"action": "enable"})),
        ["disable"] => api_rotation_ready(json!({"action": "disable"})),
        ["pause"] => api_rotation_ready(json!({"action": "pause"})),
        ["resume"] => api_rotation_ready(json!({"action": "resume"})),
        ["key", "set", provider, "--stdin"] if is_rotation_provider(provider) => {
            Ok(ApiRotationCliRequest::KeySet {
                provider: (*provider).to_string(),
            })
        }
        ["key", "set", ..] => Err(
            "API keys must be provided on stdin using --stdin, never as command arguments."
                .to_string(),
        ),
        ["key", "clear", provider] if is_rotation_provider(provider) => {
            api_rotation_ready(json!({"action": "key-clear", "provider": provider}))
        }
        ["key", "test", provider] if is_rotation_provider(provider) => {
            api_rotation_ready(json!({"action": "key-test", "provider": provider}))
        }
        ["floor", "set", provider, window, percent] if is_rotation_provider(provider) && is_rotation_window(window) => {
            let percent: u8 = percent
                .parse()
                .map_err(|_| "Floor percent must be an integer from 0 to 99".to_string())?;
            if percent > 99 {
                return Err("Floor percent must be between 0 and 99".to_string());
            }
            api_rotation_ready(json!({
                "action": "floor-set",
                "provider": provider,
                "window": window,
                "percent": percent
            }))
        }
        ["priority", "set", first, second]
            if is_rotation_provider(first)
                && is_rotation_provider(second)
                && first != second =>
        {
            api_rotation_ready(json!({
                "action": "priority-set",
                "order": [first, second]
            }))
        }
        ["provider", "lock", "set", "auto"] => api_rotation_ready(json!({
            "action": "provider-lock-set",
            "provider": Value::Null
        })),
        ["provider", "lock", "set", provider] if is_rotation_provider(provider) => {
            api_rotation_ready(json!({
                "action": "provider-lock-set",
                "provider": provider
            }))
        }
        ["volume", "list"] => api_rotation_ready(json!({"action": "volume-list"})),
        ["volume", "set", provider, alias, monthly_usd]
            if is_rotation_provider(provider) && !alias.trim().is_empty() =>
        {
            let monthly_usd: f64 = monthly_usd
                .parse()
                .map_err(|_| "Monthly volume must be a number".to_string())?;
            if !monthly_usd.is_finite() || monthly_usd < 0.0 {
                return Err("Monthly volume must be a finite non-negative number".to_string());
            }
            api_rotation_ready(json!({
                "action": "volume-set",
                "provider": provider,
                "alias": alias,
                "monthlyUsd": monthly_usd
            }))
        }
        ["volume", "reset", provider, alias]
            if is_rotation_provider(provider) && !alias.trim().is_empty() =>
        {
            api_rotation_ready(json!({
                "action": "volume-reset",
                "provider": provider,
                "alias": alias
            }))
        }
        ["model", "list"] => {
            api_rotation_ready(json!({"action": "model-list", "filter": "all"}))
        }
        ["model", "list", flag] => {
            let filter = match *flag {
                "--all" => "all",
                "--shared" => "shared",
                "--cmd-only" => "cmd-only",
                "--go-only" => "go-only",
                _ => return Err("Model list filter must be --all, --shared, --cmd-only, or --go-only".to_string()),
            };
            api_rotation_ready(json!({"action": "model-list", "filter": filter}))
        }
        ["model", "show", alias] => api_rotation_ready(json!({
            "action": "model-show",
            "alias": nonempty_alias(alias)?
        })),
        ["model", "mode", "set", alias, mode]
            if is_rotation_mode(mode) && !alias.trim().is_empty() =>
        {
            api_rotation_ready(json!({
                "action": "model-mode-set",
                "alias": alias,
                "mode": mode
            }))
        }
        ["model", "visible", "set", alias, visible]
            if !alias.trim().is_empty() && (*visible == "true" || *visible == "false") =>
        {
            api_rotation_ready(json!({
                "action": "model-visible-set",
                "alias": alias,
                "visible": *visible == "true"
            }))
        }
        ["sync"] => api_rotation_ready(json!({"action": "sync"})),
        ["remove-opencode"] => api_rotation_ready(json!({"action": "remove-opencode"})),
        _ => Err(API_ROTATION_USAGE.to_string()),
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub fn start(app: tauri::AppHandle) {
    let path = socket_path();
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            log::warn!("CLI socket directory unavailable: {error}");
            return;
        }
        if let Err(error) = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
        {
            log::warn!("CLI socket directory permission error: {error}");
            return;
        }
    }
    // The single-instance GUI owns this path. A stale socket is removable only
    // after checking that no process accepts a connection on it.
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            log::warn!("CLI socket already active");
            return;
        }
        let _ = std::fs::remove_file(&path);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            log::warn!("CLI socket unavailable: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        log::warn!("CLI socket permission error: {error}");
        let _ = std::fs::remove_file(&path);
        return;
    }
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut line = String::new();
            let result =
                if BufReader::new(&stream).read_line(&mut line).is_ok() && line.len() < 4096 {
                    serde_json::from_str::<Value>(&line)
                        .map_err(|_| "Invalid command".to_string())
                        .and_then(|request| response(&app, &request))
                } else {
                    Err("Invalid command".to_string())
                };
            let _ = writeln!(
                stream,
                "{}",
                json!({"ok": result.is_ok(), "result": result.as_ref().ok(), "error": result.err()})
            );
        }
    });
}

fn request_for(args: &[String]) -> Option<Value> {
    match args {
        [command]
            if command == "accounts"
                || command == "providers"
                || command == "limits"
                || command == "rotation-status"
                || command == "rotation-probe"
                || command == "rotation-pause"
                || command == "rotation-resume" =>
        {
            Some(json!({"op": command}))
        }
        [command, id] if command == "use" => Some(json!({"op": "use", "id": id})),
        [command, id] if command == "rotation-select" || command == "rotation-probe" => {
            Some(json!({"op": command, "id": id}))
        }
        _ => None,
    }
}

pub fn run(args: &[String]) -> i32 {
    let Some(request) = request_for(args) else {
        eprintln!("Usage: cc-switch codex-cli accounts|providers|limits|use <provider-id>|rotation-status|rotation-probe [account-id]|rotation-select <account-id>|rotation-pause|rotation-resume");
        return 2;
    };
    let mut stream = match UnixStream::connect(socket_path()) {
        Ok(stream) => stream,
        Err(_) => {
            eprintln!("CC Switch desktop app is not running in this user session");
            return 1;
        }
    };
    // Four sequential account quota queries can exceed one network timeout.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(180)));
    if writeln!(stream, "{request}").is_err() {
        eprintln!("Could not send CLI command");
        return 1;
    }
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).is_err() {
        eprintln!("CC Switch did not answer");
        return 1;
    }
    let Ok(reply) = serde_json::from_str::<Value>(&line) else {
        eprintln!("Invalid CC Switch reply");
        return 1;
    };
    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        println!("{}", reply["result"]);
        0
    } else {
        eprintln!(
            "{}",
            reply["error"]
                .as_str()
                .unwrap_or("CC Switch command failed")
        );
        1
    }
}

pub fn run_api_rotation(args: &[String]) -> i32 {
    let parsed = match parse_api_rotation_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let request = match parsed {
        ApiRotationCliRequest::Ready(request) => request,
        ApiRotationCliRequest::KeySet { provider } => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_err() {
                eprintln!("Could not read API key from stdin");
                return 2;
            }
            let key = input.trim();
            if key.is_empty() {
                eprintln!("API key from stdin cannot be empty");
                return 2;
            }
            if key.chars().count() > 4096 {
                eprintln!("API key is too long");
                return 2;
            }
            if key.chars().any(char::is_control) {
                eprintln!("API key contains control characters");
                return 2;
            }
            json!({
                "op": "api-rotation",
                "action": "key-set",
                "provider": provider,
                "key": key
            })
        }
    };
    let mut stream = match UnixStream::connect(socket_path()) {
        Ok(stream) => stream,
        Err(_) => {
            eprintln!("CC Switch desktop app is not running in this user session");
            return 1;
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(180)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    if writeln!(stream, "{request}").is_err() {
        eprintln!("Could not send CLI command");
        return 1;
    }
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).is_err() {
        eprintln!("CC Switch did not answer");
        return 1;
    }
    let Ok(reply) = serde_json::from_str::<Value>(&line) else {
        eprintln!("Invalid CC Switch reply");
        return 1;
    };
    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        println!("{}", reply["result"]);
        0
    } else {
        eprintln!(
            "{}",
            reply["error"]
                .as_str()
                .unwrap_or("CC Switch command failed")
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn api_rotation_args_map_to_socket_requests() {
        assert_eq!(
            parse_api_rotation_args(&args(&["status"])),
            Ok(ApiRotationCliRequest::Ready(
                json!({"op": "api-rotation", "action": "status"})
            ))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["check", "command-code"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "check",
                "provider": "command-code"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["enable"])),
            Ok(ApiRotationCliRequest::Ready(
                json!({"op": "api-rotation", "action": "enable"})
            ))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["floor", "set", "opencode-go", "weekly", "9"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "floor-set",
                "provider": "opencode-go",
                "window": "weekly",
                "percent": 9
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&[
                "priority",
                "set",
                "command-code",
                "opencode-go"
            ])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "priority-set",
                "order": ["command-code", "opencode-go"]
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["volume", "set", "opencode-go", "glm-5.3", "250"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "volume-set",
                "provider": "opencode-go",
                "alias": "glm-5.3",
                "monthlyUsd": 250.0
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["provider", "lock", "set", "opencode-go"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "provider-lock-set",
                "provider": "opencode-go"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["provider", "lock", "set", "auto"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "provider-lock-set",
                "provider": null
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["volume", "reset", "command-code", "glm-5.3"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "volume-reset",
                "provider": "command-code",
                "alias": "glm-5.3"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["volume", "list"])),
            Ok(ApiRotationCliRequest::Ready(
                json!({"op": "api-rotation", "action": "volume-list"})
            ))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["model", "list", "--cmd-only"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "model-list",
                "filter": "cmd-only"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["model", "show", "glm-5.3"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "model-show",
                "alias": "glm-5.3"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&[
                "model",
                "mode",
                "set",
                "glm-5.3",
                "go-first"
            ])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "model-mode-set",
                "alias": "glm-5.3",
                "mode": "go-first"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["model", "visible", "set", "glm-5.3", "false"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "model-visible-set",
                "alias": "glm-5.3",
                "visible": false
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["sync"])),
            Ok(ApiRotationCliRequest::Ready(
                json!({"op": "api-rotation", "action": "sync"})
            ))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["remove-opencode"])),
            Ok(ApiRotationCliRequest::Ready(
                json!({"op": "api-rotation", "action": "remove-opencode"})
            ))
        );
    }

    #[test]
    fn key_set_requires_stdin_and_never_embeds_key_in_args() {
        assert_eq!(
            parse_api_rotation_args(&args(&["key", "set", "opencode-go", "--stdin"])),
            Ok(ApiRotationCliRequest::KeySet {
                provider: "opencode-go".to_string()
            })
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["key", "set", "command-code", "--stdin"])),
            Ok(ApiRotationCliRequest::KeySet {
                provider: "command-code".to_string()
            })
        );
        let secret = "sk-secret-should-not-leak-or-echo";
        let error = parse_api_rotation_args(&args(&["key", "set", "opencode-go", secret]))
            .unwrap_err();
        assert!(error.contains("stdin"));
        assert!(!error.contains(secret));
        assert!(parse_api_rotation_args(&args(&["key", "set", "opencode-go", "--stdin", "extra"]))
            .is_err());
        assert!(parse_api_rotation_args(&args(&["key", "set", "bad-provider", "--stdin"])).is_err());
        assert_eq!(
            parse_api_rotation_args(&args(&["key", "clear", "opencode-go"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "key-clear",
                "provider": "opencode-go"
            })))
        );
        assert_eq!(
            parse_api_rotation_args(&args(&["key", "test", "command-code"])),
            Ok(ApiRotationCliRequest::Ready(json!({
                "op": "api-rotation",
                "action": "key-test",
                "provider": "command-code"
            })))
        );
    }

    #[test]
    fn invalid_api_rotation_cli_commands_are_rejected() {
        assert!(parse_api_rotation_args(&args(&["status", "extra"])).is_err());
        assert!(parse_api_rotation_args(&args(&["check", "bad-provider"])).is_err());
        assert!(parse_api_rotation_args(&args(&["floor", "set", "opencode-go", "weekly", "100"])).is_err());
        assert!(parse_api_rotation_args(&args(&["floor", "set", "opencode-go", "weekly", "-1"])).is_err());
        assert!(parse_api_rotation_args(&args(&["floor", "set", "opencode-go", "daily", "5"])).is_err());
        assert!(parse_api_rotation_args(&args(&["floor", "set", "bad-provider", "weekly", "5"])).is_err());
        assert!(parse_api_rotation_args(&args(&["priority", "set", "opencode-go", "opencode-go"])).is_err());
        assert!(parse_api_rotation_args(&args(&["provider", "lock", "set", "bad-provider"])).is_err());
        assert!(parse_api_rotation_args(&args(&["provider", "lock", "set"])).is_err());
        assert!(parse_api_rotation_args(&args(&["volume", "set", "opencode-go", "glm-5.3", "-1"])).is_err());
        assert!(parse_api_rotation_args(&args(&["volume", "set", "opencode-go", "glm-5.3", "nan"])).is_err());
        assert!(parse_api_rotation_args(&args(&["model", "list", "--bad"])).is_err());
        assert!(parse_api_rotation_args(&args(&["model", "show", " "] )).is_err());
        assert!(parse_api_rotation_args(&args(&["model", "mode", "set", "glm-5.3", "bad-mode"])).is_err());
        assert!(parse_api_rotation_args(&args(&["model", "visible", "set", "glm-5.3", "yes"])).is_err());
        assert!(parse_api_rotation_args(&args(&["unknown"])).is_err());
        assert!(parse_api_rotation_args(&[]).is_err());
    }

    #[test]
    fn rotation_probe_arguments_map_to_socket_requests() {
        assert_eq!(
            request_for(&["rotation-probe".to_string()]),
            Some(json!({"op": "rotation-probe"}))
        );
        assert_eq!(
            request_for(&["rotation-probe".to_string(), "account-1".to_string()]),
            Some(json!({"op": "rotation-probe", "id": "account-1"}))
        );
        assert_eq!(
            request_for(&[
                "rotation-probe".to_string(),
                "account-1".to_string(),
                "extra".to_string()
            ]),
            None
        );
    }
}
