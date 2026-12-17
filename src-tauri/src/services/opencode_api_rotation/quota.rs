use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, AUTHORIZATION};
use reqwest::StatusCode;
use serde_json::Value;

use super::types::{
    KeyState, ProviderId, ProviderQuotaSnapshot, QuotaWindow, QuotaWindowSnapshot,
};

const GO_USAGE_URL: &str = "https://opencode.ai/inference/go/v1/usage";
const GO_LEGACY_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const COMMAND_CODE_API_BASE: &str = "https://api.commandcode.ai";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const EPSILON: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq)]
pub enum QuotaFetchOutcome {
    Success(ProviderQuotaSnapshot),
    AuthError { state: KeyState, message: String },
    Error(String),
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn invalid_key_message(provider: ProviderId) -> String {
    format!("{} API key is invalid (HTTP 401)", provider.label())
}

fn no_entitlement_message(provider: ProviderId) -> String {
    match provider {
        ProviderId::OpencodeGo => {
            "OpenCode Go subscription required for this API key (HTTP 403)".to_string()
        }
        ProviderId::CommandCode => {
            "Command Code GOAT/Pro/Max API access required for this API key (HTTP 403)".to_string()
        }
    }
}

fn bearer_header(api_key: &str) -> Result<reqwest::header::HeaderValue, String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("API key is empty".to_string());
    }
    reqwest::header::HeaderValue::from_str(&format!("Bearer {trimmed}"))
        .map_err(|_| "API key contains invalid header characters".to_string())
}

fn truncate_error_text(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(240).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

pub(crate) fn parse_reset_at(value: &Value) -> Option<i64> {
    if let Some(text) = value.as_str() {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(trimmed) {
            return Some(parsed.timestamp_millis());
        }
        if let Ok(numeric) = trimmed.parse::<i64>() {
            return parse_numeric_reset(numeric);
        }
        return None;
    }
    if let Some(numeric) = value.as_i64() {
        return parse_numeric_reset(numeric);
    }
    if let Some(numeric) = value.as_f64() {
        if numeric.is_finite() && numeric > 0.0 {
            return Some(if numeric < 1_000_000_000_000.0 {
                (numeric * 1000.0) as i64
            } else {
                numeric as i64
            });
        }
    }
    None
}

fn parse_numeric_reset(value: i64) -> Option<i64> {
    if value <= 0 {
        None
    } else if value < 1_000_000_000_000 {
        Some(value * 1000)
    } else {
        Some(value)
    }
}

fn value_as_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<f64>().ok()))
        .filter(|number| number.is_finite())
}

fn snapshot_from_used_percent(used_percent: f64) -> (f64, f64) {
    let used = used_percent.clamp(0.0, 100.0);
    let remaining = (100.0 - used).clamp(0.0, 100.0);
    (used, remaining)
}

pub fn parse_opencode_go_usage(
    body: &Value,
    now: i64,
) -> Result<ProviderQuotaSnapshot, String> {
    let usage = body
        .get("usage")
        .and_then(Value::as_object)
        .ok_or_else(|| "Missing 'usage' field in OpenCode Go response".to_string())?;

    let mut snapshot = ProviderQuotaSnapshot {
        polled_at: Some(now),
        last_success_at: Some(now),
        ..Default::default()
    };

    for (key, window) in [
        ("rolling", QuotaWindow::FiveHour),
        ("weekly", QuotaWindow::Weekly),
        ("monthly", QuotaWindow::Monthly),
    ] {
        let Some(entry) = usage.get(key) else {
            continue;
        };
        let Some(percent) = entry.get("percent").and_then(value_as_f64) else {
            continue;
        };
        let (used, remaining) = snapshot_from_used_percent(percent);
        let status = entry.get("status").and_then(Value::as_str).unwrap_or("ok");
        let exhausted = status.eq_ignore_ascii_case("rate-limited") || used >= 100.0 - EPSILON;
        let resets_at = if used > 0.0 || exhausted {
            entry.get("resetsAt").and_then(parse_reset_at)
        } else {
            None
        };
        let window_snapshot = QuotaWindowSnapshot {
            used_percent: Some(used),
            remaining_percent: Some(remaining),
            resets_at,
            exhausted,
        };
        match window {
            QuotaWindow::FiveHour => snapshot.five_hour = Some(window_snapshot),
            QuotaWindow::Weekly => snapshot.weekly = Some(window_snapshot),
            QuotaWindow::Monthly => snapshot.monthly = Some(window_snapshot),
        }
    }

    if snapshot.five_hour.is_none() && snapshot.weekly.is_none() && snapshot.monthly.is_none()
    {
        return Err("Unexpected OpenCode Go usage response shape".to_string());
    }
    Ok(snapshot)
}

fn parse_limit_window(value: Option<&Value>) -> Option<QuotaWindowSnapshot> {
    let window = value?;
    let used = window.get("used").and_then(value_as_f64)?.max(0.0);
    let cap = window.get("cap").and_then(value_as_f64)?;
    if cap <= 0.0 {
        return None;
    }
    let used_percent = ((used / cap) * 100.0).clamp(0.0, 100.0);
    let remaining_percent = (100.0 - used_percent).clamp(0.0, 100.0);
    let exceeded = window
        .get("exceeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let exhausted = exceeded || used >= cap - EPSILON;
    let resets_at = if used > 0.0 || exhausted {
        window.get("resetAt").and_then(parse_reset_at)
    } else {
        None
    };
    Some(QuotaWindowSnapshot {
        used_percent: Some(used_percent),
        remaining_percent: Some(remaining_percent),
        resets_at,
        exhausted,
    })
}

pub(crate) fn command_code_plan_blocked(plan_id: Option<&str>) -> bool {
    let Some(plan) = plan_id.map(str::trim).filter(|plan| !plan.is_empty()) else {
        return false;
    };
    let plan = plan.to_ascii_lowercase();
    plan == "go"
        || plan == "individual-go"
        || plan == "provider"
        || plan == "free"
        || plan.ends_with("-go")
}

pub fn parse_command_code_quota(
    credits_response: &Value,
    subscription_response: Option<&Value>,
    summary_response: &Value,
    now: i64,
) -> Result<ProviderQuotaSnapshot, String> {
    let Some(credit_root) = credits_response.get("credits") else {
        return Err("Missing 'credits' field in response".to_string());
    };
    let Some(total_cost) = summary_response
        .get("totalCost")
        .and_then(value_as_f64)
        .map(|value| value.max(0.0))
    else {
        return Err("Missing 'totalCost' field in response".to_string());
    };

    let mut snapshot = ProviderQuotaSnapshot {
        polled_at: Some(now),
        last_success_at: Some(now),
        ..Default::default()
    };

    if let Some(window_limits) = credits_response
        .get("windowLimits")
        .or_else(|| credit_root.get("windowLimits"))
    {
        if window_limits
            .get("limited")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            snapshot.five_hour = parse_limit_window(window_limits.get("fiveHour"));
            snapshot.weekly = parse_limit_window(window_limits.get("weekly"));
        }
    }

    let monthly_remaining = credit_root
        .get("monthlyCredits")
        .and_then(value_as_f64)
        .unwrap_or(0.0)
        .max(0.0);
    let period_end = subscription_response
        .and_then(|body| body.get("data"))
        .and_then(|data| data.get("currentPeriodEnd"))
        .and_then(parse_reset_at);

    if total_cost > 0.0 || monthly_remaining > 0.0 {
        let denominator = total_cost + monthly_remaining;
        let used_percent = if denominator > 0.0 {
            ((total_cost / denominator) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let remaining_percent = (100.0 - used_percent).clamp(0.0, 100.0);
        snapshot.monthly = Some(QuotaWindowSnapshot {
            used_percent: Some(used_percent),
            remaining_percent: Some(remaining_percent),
            resets_at: period_end,
            exhausted: monthly_remaining <= 0.0 || used_percent >= 100.0 - EPSILON,
        });
    }

    if snapshot.five_hour.is_none() && snapshot.weekly.is_none() && snapshot.monthly.is_none()
    {
        return Err("Unexpected Command Code quota response shape".to_string());
    }
    Ok(snapshot)
}

async fn send_go_usage_get(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
) -> Result<reqwest::Response, String> {
    let auth = bearer_header(api_key)?;
    client
        .get(url)
        .header(AUTHORIZATION, auth)
        .header(ACCEPT, "application/json")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("Network error: {error}"))
}

async fn fetch_opencode_go(api_key: &str) -> QuotaFetchOutcome {
    let client = crate::proxy::http_client::get();
    let mut response = match send_go_usage_get(&client, GO_USAGE_URL, api_key).await {
        Ok(response) => response,
        Err(message) => return QuotaFetchOutcome::Error(message),
    };

    if response.status() == StatusCode::NOT_FOUND {
        response = match send_go_usage_get(&client, GO_LEGACY_USAGE_URL, api_key).await {
            Ok(response) => response,
            Err(message) => return QuotaFetchOutcome::Error(message),
        };
    }

    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        return QuotaFetchOutcome::AuthError {
            state: KeyState::InvalidAuth,
            message: invalid_key_message(ProviderId::OpencodeGo),
        };
    }
    if status == StatusCode::FORBIDDEN {
        return QuotaFetchOutcome::AuthError {
            state: KeyState::NoEntitlement,
            message: no_entitlement_message(ProviderId::OpencodeGo),
        };
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return QuotaFetchOutcome::Error(format!(
            "OpenCode Go usage API error (HTTP {status}): {}",
            truncate_error_text(&body)
        ));
    }

    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(error) => {
            return QuotaFetchOutcome::Error(format!("Failed to read response: {error}"));
        }
    };
    let body = match serde_json::from_slice::<Value>(&bytes) {
        Ok(body) => body,
        Err(error) => {
            return QuotaFetchOutcome::Error(format!("Failed to parse response: {error}"));
        }
    };
    match parse_opencode_go_usage(&body, now_millis()) {
        Ok(snapshot) => QuotaFetchOutcome::Success(snapshot),
        Err(message) => QuotaFetchOutcome::Error(message),
    }
}

enum CommandCodeFetchError {
    Auth(KeyState, String),
    Error(String),
}

async fn command_code_get_json(
    client: &reqwest::Client,
    path: &str,
    params: &[(&str, &str)],
    api_key: &str,
) -> Result<Value, CommandCodeFetchError> {
    let mut url = url::Url::parse(&format!("{COMMAND_CODE_API_BASE}{path}"))
        .map_err(|error| CommandCodeFetchError::Error(format!("Invalid URL: {error}")))?;
    if !params.is_empty() {
        let mut query = url.query_pairs_mut();
        for (key, value) in params {
            query.append_pair(key, value);
        }
    }
    let auth =
        bearer_header(api_key).map_err(|message| CommandCodeFetchError::Error(message))?;
    let response = client
        .get(url)
        .header(AUTHORIZATION, auth)
        .header(ACCEPT, "application/json")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| CommandCodeFetchError::Error(format!("Network error: {error}")))?;

    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        return Err(CommandCodeFetchError::Auth(
            KeyState::InvalidAuth,
            invalid_key_message(ProviderId::CommandCode),
        ));
    }
    if status == StatusCode::FORBIDDEN {
        return Err(CommandCodeFetchError::Auth(
            KeyState::NoEntitlement,
            no_entitlement_message(ProviderId::CommandCode),
        ));
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(CommandCodeFetchError::Error(format!(
            "Command Code API error (HTTP {status}): {}",
            truncate_error_text(&body)
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| CommandCodeFetchError::Error(format!("Failed to read response: {error}")))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        CommandCodeFetchError::Error(format!("Failed to parse response: {error}"))
    })
}

async fn fetch_command_code(api_key: &str) -> QuotaFetchOutcome {
    let client = crate::proxy::http_client::get();
    let whoami = match command_code_get_json(
        &client,
        "/alpha/whoami",
        &[("limits", "1")],
        api_key,
    )
    .await
    {
        Ok(value) => value,
        Err(CommandCodeFetchError::Auth(state, message)) => {
            return QuotaFetchOutcome::AuthError { state, message };
        }
        Err(CommandCodeFetchError::Error(message)) => {
            return QuotaFetchOutcome::Error(message);
        }
    };
    let org_id = whoami
        .get("org")
        .and_then(|org| org.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut org_params: Vec<(&str, &str)> = Vec::new();
    if let Some(org_id) = org_id.as_deref() {
        org_params.push(("orgId", org_id));
    }

    let credits = match command_code_get_json(
        &client,
        "/alpha/billing/credits",
        &org_params,
        api_key,
    )
    .await
    {
        Ok(value) => value,
        Err(CommandCodeFetchError::Auth(state, message)) => {
            return QuotaFetchOutcome::AuthError { state, message };
        }
        Err(CommandCodeFetchError::Error(message)) => {
            return QuotaFetchOutcome::Error(message);
        }
    };

    let subscription = match command_code_get_json(
        &client,
        "/alpha/billing/subscriptions",
        &org_params,
        api_key,
    )
    .await
    {
        Ok(value) => Some(value),
        Err(CommandCodeFetchError::Auth(state, message)) => {
            return QuotaFetchOutcome::AuthError { state, message };
        }
        Err(CommandCodeFetchError::Error(message)) => {
            return QuotaFetchOutcome::Error(message);
        }
    };

    let plan_id = subscription
        .as_ref()
        .and_then(|body| body.get("data"))
        .and_then(|data| data.get("planId"))
        .and_then(Value::as_str)
        .or_else(|| {
            credits
                .get("credits")
                .and_then(|credits| credits.get("planId"))
                .and_then(Value::as_str)
        });
    if command_code_plan_blocked(plan_id) {
        return QuotaFetchOutcome::AuthError {
            state: KeyState::NoEntitlement,
            message: format!(
                "Command Code GOAT/Pro/Max API plan required for this API key (plan: {})",
                plan_id.unwrap_or("unknown")
            ),
        };
    }

    let period_start = subscription
        .as_ref()
        .and_then(|body| body.get("data"))
        .and_then(|data| data.get("currentPeriodStart"))
        .and_then(Value::as_str);
    let mut summary_params: Vec<(&str, &str)> = Vec::new();
    if let Some(period_start) = period_start {
        summary_params.push(("since", period_start));
    }
    if let Some(org_id) = org_id.as_deref() {
        summary_params.push(("orgId", org_id));
    }
    let summary = match command_code_get_json(
        &client,
        "/alpha/usage/summary",
        &summary_params,
        api_key,
    )
    .await
    {
        Ok(value) => value,
        Err(CommandCodeFetchError::Auth(state, message)) => {
            return QuotaFetchOutcome::AuthError { state, message };
        }
        Err(CommandCodeFetchError::Error(message)) => {
            return QuotaFetchOutcome::Error(message);
        }
    };

    match parse_command_code_quota(
        &credits,
        subscription.as_ref(),
        &summary,
        now_millis(),
    ) {
        Ok(snapshot) => QuotaFetchOutcome::Success(snapshot),
        Err(message) => QuotaFetchOutcome::Error(message),
    }
}

pub async fn fetch_provider_quota(provider: ProviderId, api_key: &str) -> QuotaFetchOutcome {
    if api_key.trim().is_empty() {
        return QuotaFetchOutcome::AuthError {
            state: KeyState::Missing,
            message: format!("No API key configured for {}",
                provider.label()),
        };
    }
    match provider {
        ProviderId::OpencodeGo => fetch_opencode_go(api_key).await,
        ProviderId::CommandCode => fetch_command_code(api_key).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rfc3339_ms(value: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn parses_opencode_go_three_windows_and_placeholder_reset() {
        let body = serde_json::json!({
            "usage": {
                "rolling": {
                    "status": "ok",
                    "percent": 30,
                    "resetsAt": "2026-11-21T15:00:00.000Z"
                },
                "weekly": {
                    "status": "rate-limited",
                    "percent": 100,
                    "resetsAt": "2026-11-23T00:00:00.000Z"
                },
                "monthly": {
                    "status": "ok",
                    "percent": 50,
                    "resetsAt": "2026-12-01T00:00:00.000Z"
                }
            }
        });
        let snapshot = parse_opencode_go_usage(&body, 1000).unwrap();
        assert_eq!(snapshot.polled_at, Some(1000));
        assert_eq!(snapshot.last_success_at, Some(1000));
        assert!(!snapshot.stale);
        let rolling = snapshot.five_hour.unwrap();
        assert_eq!(rolling.used_percent, Some(30.0));
        assert_eq!(rolling.remaining_percent, Some(70.0));
        assert_eq!(
            rolling.resets_at,
            Some(rfc3339_ms("2026-11-21T15:00:00.000Z"))
        );
        assert!(!rolling.exhausted);
        let weekly = snapshot.weekly.unwrap();
        assert!(weekly.exhausted);
        assert_eq!(weekly.remaining_percent, Some(0.0));
        let monthly = snapshot.monthly.unwrap();
        assert_eq!(monthly.used_percent, Some(50.0));
        assert!(!monthly.exhausted);

        let zero = serde_json::json!({
            "usage": {
                "rolling": {
                    "status": "ok",
                    "percent": 0,
                    "resetsAt": "2026-11-21T15:00:00.000Z"
                }
            }
        });
        let snapshot = parse_opencode_go_usage(&zero, 1000).unwrap();
        let rolling = snapshot.five_hour.unwrap();
        assert_eq!(rolling.resets_at, None);
        assert_eq!(rolling.remaining_percent, Some(100.0));
        assert!(!rolling.exhausted);
    }

    #[test]
    fn opencode_malformed_becomes_error_not_empty_snapshot() {
        assert!(parse_opencode_go_usage(&serde_json::json!({}), 1).is_err());
        assert!(parse_opencode_go_usage(
            &serde_json::json!({"usage": {"rolling": {"status": "ok"}}}),
            1
        )
        .is_err());
    }

    #[test]
    fn invalid_or_missing_percent_is_skipped_defensively() {
        let body = serde_json::json!({
            "usage": {
                "rolling": {"status": "ok"},
                "weekly": {"status": "ok", "percent": "not-a-number"},
                "monthly": {"status": "ok", "percent": 25}
            }
        });
        let snapshot = parse_opencode_go_usage(&body, 1).unwrap();
        assert!(snapshot.five_hour.is_none());
        assert!(snapshot.weekly.is_none());
        assert_eq!(snapshot.monthly.unwrap().remaining_percent, Some(75.0));
    }

    #[test]
    fn parses_command_code_goat_limited_windows_and_monthly_without_extra_credits() {
        let credits = serde_json::json!({
            "credits": {
                "monthlyCredits": 70,
                "purchasedCredits": 20,
                "freeCredits": 5,
                "planId": "individual-goat"
            },
            "windowLimits": {
                "limited": true,
                "fiveHour": {
                    "used": 4.0,
                    "cap": 14.34,
                    "exceeded": false,
                    "resetAt": "2026-09-12T18:00:00.000Z"
                },
                "weekly": {
                    "used": 12.0,
                    "cap": 35.08,
                    "exceeded": false,
                    "resetAt": "2026-09-16T00:00:00.000Z"
                }
            }
        });
        let subscription = serde_json::json!({
            "data": {
                "planId": "individual-goat",
                "currentPeriodStart": "2026-09-01T00:00:00.000Z",
                "currentPeriodEnd": "2026-10-01T00:00:00.000Z"
            }
        });
        let summary = serde_json::json!({"totalCost": 7.0});
        let snapshot =
            parse_command_code_quota(&credits, Some(&subscription), &summary, 5000).unwrap();
        assert_eq!(snapshot.polled_at, Some(5000));
        let five = snapshot.five_hour.unwrap();
        assert!((five.used_percent.unwrap() - 4.0 / 14.34 * 100.0).abs() < 1e-6);
        assert_eq!(
            five.resets_at,
            Some(rfc3339_ms("2026-09-12T18:00:00.000Z"))
        );
        let weekly = snapshot.weekly.unwrap();
        assert!((weekly.used_percent.unwrap() - 12.0 / 35.08 * 100.0).abs() < 1e-6);
        let monthly = snapshot.monthly.unwrap();
        assert!((monthly.used_percent.unwrap() - (7.0 / 77.0 * 100.0)).abs() < 1e-6);
        assert_eq!(
            monthly.resets_at,
            Some(rfc3339_ms("2026-10-01T00:00:00.000Z"))
        );
        assert!(!monthly.exhausted);
    }

    #[test]
    fn command_code_unlimited_omits_rolling_windows_and_exposes_monthly() {
        let credits = serde_json::json!({
            "credits": {
                "monthlyCredits": 70,
                "purchasedCredits": 0,
                "freeCredits": 0,
                "windowLimits": {"limited": false}
            }
        });
        let subscription = serde_json::json!({
            "data": {"planId": "individual-goat", "currentPeriodEnd": "2026-10-01T00:00:00.000Z"}
        });
        let summary = serde_json::json!({"totalCost": 0});
        let snapshot =
            parse_command_code_quota(&credits, Some(&subscription), &summary, 1).unwrap();
        assert!(snapshot.five_hour.is_none());
        assert!(snapshot.weekly.is_none());
        let monthly = snapshot.monthly.unwrap();
        assert_eq!(monthly.used_percent, Some(0.0));
        assert_eq!(monthly.remaining_percent, Some(100.0));
        assert_eq!(
            monthly.resets_at,
            Some(rfc3339_ms("2026-10-01T00:00:00.000Z"))
        );
    }

    #[test]
    fn command_code_missing_credits_or_total_cost_is_error() {
        assert!(parse_command_code_quota(&serde_json::json!({}), None, &serde_json::json!({}), 1)
            .unwrap_err()
            .contains("Missing 'credits'"));
        assert!(
            parse_command_code_quota(&serde_json::json!({"credits": {}}), None, &serde_json::json!({}), 1)
                .unwrap_err()
                .contains("Missing 'totalCost'")
        );
    }

    #[test]
    fn command_code_go_provider_plan_is_no_entitlement() {
        assert!(command_code_plan_blocked(Some("individual-go")));
        assert!(command_code_plan_blocked(Some("go")));
        assert!(command_code_plan_blocked(Some("provider")));
        assert!(command_code_plan_blocked(Some("free")));
        assert!(!command_code_plan_blocked(Some("individual-goat")));
        assert!(!command_code_plan_blocked(Some("pro")));
        assert!(!command_code_plan_blocked(Some("team-pro")));
        assert!(!command_code_plan_blocked(None));
    }

    #[test]
    fn limit_window_zero_usage_drops_reset_and_records_exceeded() {
        let zero = serde_json::json!({"used": 0, "cap": 14, "exceeded": false, "resetAt": 0});
        let snapshot = parse_limit_window(Some(&zero)).unwrap();
        assert_eq!(snapshot.used_percent, Some(0.0));
        assert_eq!(snapshot.resets_at, None);
        assert!(!snapshot.exhausted);

        let exceeded = serde_json::json!({"used": 14, "cap": 14, "exceeded": true, "resetAt": 1893456000000i64});
        let snapshot = parse_limit_window(Some(&exceeded)).unwrap();
        assert!(snapshot.exhausted);
        assert_eq!(snapshot.remaining_percent, Some(0.0));
        assert_eq!(snapshot.resets_at, Some(1893456000000));
    }
}
