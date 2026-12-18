use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::response_processor::strip_hop_by_hop_response_headers;
use crate::services::opencode_api_rotation::{
    self, ProviderId, RouteError, SelectedRoute, UpstreamFailureKind,
};

const GO_CHAT_COMPLETIONS_URL: &str =
    "https://opencode.ai/inference/go/openai/v1/chat/completions";
const COMMAND_CODE_CHAT_COMPLETIONS_URL: &str =
    "https://api.commandcode.ai/provider/v1/chat/completions";
const ROLLING_USER_AGENT: &str = "cc-switch-opencode-rotation/1.0";
const MAX_ERROR_TOKENS_CHARS: usize = 4096;
const UPSTREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(300);
const UPSTREAM_ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(30);

struct UpstreamUrls {
    go: String,
    command_code: String,
}

impl UpstreamUrls {
    fn production() -> Self {
        Self {
            go: GO_CHAT_COMPLETIONS_URL.to_string(),
            command_code: COMMAND_CODE_CHAT_COMPLETIONS_URL.to_string(),
        }
    }

    fn for_provider(&self, provider: ProviderId) -> &str {
        match provider {
            ProviderId::OpencodeGo => &self.go,
            ProviderId::CommandCode => &self.command_code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpstreamErrorClass {
    AuthInvalid,
    NoEntitlement,
    RateLimit { retry_after_seconds: Option<u64> },
    RetryableServer,
    NonRetryable,
}

pub async fn handle_rolling_models() -> Response {
    match opencode_api_rotation::models_for_listing() {
        Ok(models) => {
            let data: Vec<Value> = models
                .into_iter()
                .map(|model| {
                    json!({
                        "id": model.alias,
                        "object": "model",
                        "created": 0,
                        "owned_by": "cc-switch-rolling",
                        "name": model.display_name,
                        "mode": model.mode.as_str(),
                        "route_only": model.route_only.map(ProviderId::as_str)
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!({"object": "list", "data": data}))).into_response()
        }
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "rotation_config_error",
            error,
            None,
        ),
    }
}

pub async fn handle_rolling_chat_completions(request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let body_bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                format!("Failed to read request body: {error}"),
                None,
            )
        }
    };
    let body: Value = match serde_json::from_slice(&body_bytes) {
        Ok(body) => body,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                format!("Invalid JSON request body: {error}"),
                None,
            )
        }
    };
    let Some(alias) = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Request body must include a non-empty string model",
            None,
        );
    };
    let client = crate::proxy::http_client::get_rolling_streaming();
    execute_rolling_chat(&client, &alias, &body, &headers).await
}

async fn execute_rolling_chat(
    client: &reqwest::Client,
    alias: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Response {
    let urls = UpstreamUrls::production();
    execute_chat_with(
        client,
        alias,
        body,
        headers,
        &urls,
        opencode_api_rotation::resolve_route,
        opencode_api_rotation::provider_api_key,
        opencode_api_rotation::mark_upstream_failure,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_chat_with<P, K, R>(
    client: &reqwest::Client,
    alias: &str,
    body: &Value,
    headers: &HeaderMap,
    urls: &UpstreamUrls,
    mut resolve_route: P,
    mut key_for: K,
    mut report_failure: R,
) -> Response
where
    P: FnMut(&str, &[ProviderId]) -> Result<SelectedRoute, RouteError> + Send,
    K: FnMut(ProviderId) -> Result<String, String> + Send,
    R: FnMut(ProviderId, UpstreamFailureKind, Option<u64>) + Send,
{
    let session = go_session_id(headers, body);
    let accept = accept_header(headers);
    let mut excluded: Vec<ProviderId> = Vec::new();
    let mut last_error_response: Option<Response> = None;

    for attempt in 0..2 {
        let route = match resolve_route(alias, &excluded) {
            Ok(route) => route,
            Err(error) => {
                return last_error_response.take().unwrap_or_else(|| route_error_response(error));
            }
        };
        let api_key = match key_for(route.provider) {
            Ok(key) if !key.trim().is_empty() => key,
            Ok(_) | Err(_) => {
                return last_error_response.take().unwrap_or_else(|| {
                    error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "provider_unavailable",
                        format!("No API key configured for {}", route.provider.label()),
                        None,
                    )
                });
            }
        };
        let upstream_body =
            match build_upstream_body(body, &route.upstream_model_id, route.omit_reasoning_effort)
            {
                Ok(value) => value,
                Err(message) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        message,
                        None,
                    )
                }
            };
        let upstream_url = urls.for_provider(route.provider);
        let send_result = send_upstream_attempt(
            client,
            upstream_url,
            route.provider,
            &api_key,
            &upstream_body,
            Some(session.as_str()),
            Some(accept.as_str()),
        )
        .await;

        match send_result {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return streaming_response(response, route.provider);
                }
                let upstream_headers = response.headers().clone();
                let body_bytes = match tokio::time::timeout(
                    UPSTREAM_ERROR_BODY_TIMEOUT,
                    response.bytes(),
                )
                .await
                {
                    Ok(Ok(bytes)) => bytes.to_vec(),
                    _ => Vec::new(),
                };
                let class = classify_upstream_error(
                    route.provider,
                    status,
                    &upstream_headers,
                    &body_bytes,
                );
                match class {
                    UpstreamErrorClass::NonRetryable => {
                        return passthrough_error_response(status, &upstream_headers, body_bytes);
                    }
                    UpstreamErrorClass::AuthInvalid => {
                        report_failure(route.provider, UpstreamFailureKind::InvalidAuth, None);
                    }
                    UpstreamErrorClass::NoEntitlement => {
                        report_failure(route.provider, UpstreamFailureKind::NoEntitlement, None);
                    }
                    UpstreamErrorClass::RateLimit {
                        retry_after_seconds,
                    } => {
                        report_failure(
                            route.provider,
                            UpstreamFailureKind::RateLimit,
                            retry_after_seconds,
                        );
                    }
                    UpstreamErrorClass::RetryableServer => {
                        report_failure(route.provider, UpstreamFailureKind::ServerError, None);
                    }
                }
                last_error_response = Some(passthrough_error_response(
                    status,
                    &upstream_headers,
                    body_bytes,
                ));
                excluded.push(route.provider);
                if attempt == 0 {
                    continue;
                }
                return last_error_response
                    .take()
                    .unwrap_or_else(|| upstream_failure_response(route.provider));
            }
            Err(error) => {
                report_failure(route.provider, UpstreamFailureKind::TransportError, None);
                if attempt == 0 {
                    excluded.push(route.provider);
                    last_error_response = Some(error_response(
                        StatusCode::BAD_GATEWAY,
                        "upstream_unavailable",
                        format!("Upstream request to {} failed: {error}", route.provider.label()),
                        None,
                    ));
                    continue;
                }
                return error_response(
                    StatusCode::BAD_GATEWAY,
                    "upstream_unavailable",
                    format!("Upstream request to {} failed: {error}", route.provider.label()),
                    None,
                );
            }
        }
    }
    last_error_response
        .take()
        .unwrap_or_else(|| error_response(StatusCode::BAD_GATEWAY, "upstream_error", "No upstream attempt was made", None))
}

fn build_upstream_body(
    body: &Value,
    upstream_model_id: &str,
    omit_reasoning_effort: bool,
) -> Result<Value, String> {
    let mut rewritten = body.clone();
    let Some(object) = rewritten.as_object_mut() else {
        return Err("Request body must be a JSON object".to_string());
    };
    object.insert(
        "model".to_string(),
        Value::String(upstream_model_id.to_string()),
    );
    if omit_reasoning_effort {
        object.remove("reasoning_effort");
        object.remove("reasoningEffort");
    }
    Ok(rewritten)
}

fn accept_header(headers: &HeaderMap) -> String {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("application/json")
        .to_string()
}

fn native_session_header(headers: &HeaderMap) -> Option<&str> {
    [
        "x-opencode-session",
        "x-claude-code-session-id",
        "session-id",
        "session_id",
        "x-session-id",
    ]
    .iter()
    .find_map(|name| {
        headers
            .get(*name)?
            .to_str()
            .ok()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

fn without_cache_control(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), without_cache_control(value)))
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.iter().map(without_cache_control).collect())
        }
        other => other.clone(),
    }
}

fn conversation_fingerprint(body: &Value) -> Option<String> {
    let messages = body.get("messages").and_then(Value::as_array)?;
    let system = messages.iter().find(|message| {
        matches!(
            message.get("role").and_then(Value::as_str),
            Some("system" | "developer")
        )
    });
    let first_user = messages
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    if system.is_none() && first_user.is_none() {
        return None;
    }
    let mut hasher = Sha256::new();
    if let Some(system) = system {
        hasher.update(without_cache_control(system).to_string().as_bytes());
    }
    if let Some(user) = first_user {
        hasher.update(without_cache_control(user).to_string().as_bytes());
    }
    let digest = format!("{:x}", hasher.finalize());
    Some(format!("ccsw-{}", &digest[..32]))
}

fn go_session_id(headers: &HeaderMap, body: &Value) -> String {
    if let Some(existing) = native_session_header(headers) {
        return existing.to_string();
    }
    if let Some(fingerprint) = conversation_fingerprint(body) {
        return fingerprint;
    }
    format!("ccsw-{}", uuid::Uuid::new_v4().simple())
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

fn body_tokens(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .take(MAX_ERROR_TOKENS_CHARS)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn classify_upstream_error(
    _provider: ProviderId,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> UpstreamErrorClass {
    if status == StatusCode::UNAUTHORIZED {
        return UpstreamErrorClass::AuthInvalid;
    }
    if status == StatusCode::FORBIDDEN {
        let tokens = body_tokens(body);
        if tokens.contains("entitlementerror")
            || tokens.contains("upgrade_required")
            || tokens.contains("subscription required")
            || tokens.contains("api access")
            || tokens.contains("goat/pro/max")
        {
            return UpstreamErrorClass::NoEntitlement;
        }
        return UpstreamErrorClass::NonRetryable;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return UpstreamErrorClass::RateLimit {
            retry_after_seconds: parse_retry_after(headers),
        };
    }
    if status.is_server_error() {
        return UpstreamErrorClass::RetryableServer;
    }
    UpstreamErrorClass::NonRetryable
}

#[allow(clippy::too_many_arguments)]
async fn send_upstream_attempt(
    client: &reqwest::Client,
    url: &str,
    provider: ProviderId,
    api_key: &str,
    body: &Value,
    session: Option<&str>,
    accept: Option<&str>,
) -> Result<reqwest::Response, String> {
    let mut request = client
        .post(url)
        .bearer_auth(api_key.trim())
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::ACCEPT,
            accept.unwrap_or("application/json"),
        )
        .header(header::USER_AGENT, ROLLING_USER_AGENT)
        .json(body);
    if let Some(session) = session.map(str::trim).filter(|value| !value.is_empty()) {
        match provider {
            ProviderId::OpencodeGo => {
                request = request.header("x-opencode-session", session);
            }
            ProviderId::CommandCode => {
                request = request.header("CommandCode-Session-Id", session);
            }
        }
    }
    match tokio::time::timeout(UPSTREAM_HEADER_TIMEOUT, request.send()).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err(format!(
            "upstream response headers timed out after {}s",
            UPSTREAM_HEADER_TIMEOUT.as_secs()
        )),
    }
}

fn streaming_response(response: reqwest::Response, provider: ProviderId) -> Response {
    let status = response.status();
    let mut response_headers = response.headers().clone();
    strip_hop_by_hop_response_headers(&mut response_headers);
    response_headers.remove(header::CONTENT_LENGTH);
    if let Ok(provider_value) = HeaderValue::from_str(provider.as_str()) {
        response_headers.insert("x-cc-switch-rotation-provider", provider_value);
    }
    let stream = response.bytes_stream().map(|result| {
        result.map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })
    });
    let body = Body::from_stream(stream);
    let mut builder = axum::http::Response::builder().status(status);
    for (name, value) in response_headers.iter() {
        builder = builder.header(name.clone(), value.clone());
    }
    builder.body(body).unwrap_or_else(|error| {
        error_response(
            StatusCode::BAD_GATEWAY,
            "upstream_response_error",
            format!("Failed to build upstream response: {error}"),
            None,
        )
    })
}

fn error_response(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    retry_after_seconds: Option<u64>,
) -> Response {
    let error_type = match status {
        StatusCode::BAD_REQUEST => "invalid_request_error",
        StatusCode::UNAUTHORIZED => "authentication_error",
        StatusCode::FORBIDDEN => "permission_error",
        StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
        _ => "server_error",
    };
    let mut response = (
        status,
        Json(json!({
            "error": {
                "message": message.into(),
                "type": error_type,
                "code": code
            }
        })),
    )
        .into_response();
    if let Some(seconds) = retry_after_seconds {
        if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

fn route_error_response(error: RouteError) -> Response {
    let status = match &error {
        RouteError::UnknownModel(_) => StatusCode::BAD_REQUEST,
        RouteError::AllExhausted(_) => StatusCode::TOO_MANY_REQUESTS,
        RouteError::Config(_) => StatusCode::INTERNAL_SERVER_ERROR,
        RouteError::Disabled | RouteError::Paused | RouteError::NoUsableProvider(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    error_response(status, error.code(), error.message(), None)
}

fn passthrough_error_response(
    status: StatusCode,
    headers: &HeaderMap,
    body_bytes: Vec<u8>,
) -> Response {
    if body_bytes.is_empty() {
        return error_response(
            status,
            "upstream_error",
            format!("Upstream returned HTTP {status}"),
            None,
        );
    }
    let content_type = headers.get(header::CONTENT_TYPE).cloned();
    let mut builder = axum::http::Response::builder().status(status);
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    builder
        .body(Body::from(bytes::Bytes::from(body_bytes)))
        .unwrap_or_else(|_| {
            error_response(
                status,
                "upstream_error",
                "Upstream error response",
                None,
            )
        })
}

fn upstream_failure_response(provider: ProviderId) -> Response {
    error_response(
        StatusCode::BAD_GATEWAY,
        "upstream_error",
        format!("{} upstream request failed", provider.label()),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_api_rotation::SelectionReason;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    struct MockResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    fn spawn_mock_server(
        responses: Vec<MockResponse>,
    ) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let handle = thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .ok();
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => {
                            buffer.extend_from_slice(&chunk[..read]);
                            if request_complete(&buffer) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                captured_clone
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer).to_string());
                let reason = match response.status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    502 => "Bad Gateway",
                    _ => "Status",
                };
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nConnection: close\r\nContent-Length: {}\r\n",
                    response.status,
                    reason,
                    response.body.len()
                );
                for (name, value) in &response.headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(response.body.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{address}"), captured, handle)
    }

    fn request_complete(buffer: &[u8]) -> bool {
        let Some(header_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
            return false;
        };
        let headers = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
        let content_length = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        buffer.len() >= header_end + 4 + content_length
    }

    fn json_response(status: u16, body: &str) -> MockResponse {
        MockResponse {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.to_string(),
        }
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
    }

    #[test]
    fn rewrites_only_model_alias_and_preserves_request_fields() {
        let body = json!({
            "model": "glm-5.3",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
            "stream_options": {"include_usage": true},
            "tools": [{"type": "function", "function": {"name": "tool"}}]
        });
        let rewritten = build_upstream_body(&body, "zai-org/GLM-5.3", false).unwrap();
        assert_eq!(rewritten["model"], "zai-org/GLM-5.3");
        assert_eq!(rewritten["messages"], body["messages"]);
        assert_eq!(rewritten["stream"], true);
        assert_eq!(rewritten["stream_options"], body["stream_options"]);
        assert_eq!(rewritten["tools"], body["tools"]);
        assert!(build_upstream_body(&json!([]), "x", false).is_err());

        let reasoning_body = json!({
            "model": "inkling-cmd",
            "reasoning_effort": "high",
            "reasoningEffort": "high",
            "messages": []
        });
        let stripped =
            build_upstream_body(&reasoning_body, "thinkingmachines/inkling", true).unwrap();
        assert!(stripped.get("reasoning_effort").is_none());
        assert!(stripped.get("reasoningEffort").is_none());
        let preserved =
            build_upstream_body(&reasoning_body, "deepseek/deepseek-v4.1-flash", false).unwrap();
        assert_eq!(preserved["reasoning_effort"], "high");
        assert_eq!(preserved["reasoningEffort"], "high");
    }

    #[test]
    fn go_session_is_stable_across_turns_and_prefers_client_header() {
        let first = json!({
            "messages": [
                {"role": "system", "content": "You are helpful"},
                {"role": "user", "content": "first question"}
            ]
        });
        let later = json!({
            "messages": [
                {"role": "system", "content": "You are helpful"},
                {"role": "user", "content": "first question"},
                {"role": "assistant", "content": "answer"},
                {"role": "user", "content": "follow-up"}
            ]
        });
        let other = json!({
            "messages": [
                {"role": "system", "content": "You are helpful"},
                {"role": "user", "content": "different first question"}
            ]
        });
        let headers = HeaderMap::new();
        let session_a = go_session_id(&headers, &first);
        let session_b = go_session_id(&headers, &later);
        let session_c = go_session_id(&headers, &other);
        assert_eq!(session_a, session_b);
        assert_ne!(session_a, session_c);
        assert!(session_a.starts_with("ccsw-"));

        let mut explicit = HeaderMap::new();
        explicit.insert("x-opencode-session", HeaderValue::from_static("ses_client"));
        assert_eq!(go_session_id(&explicit, &first), "ses_client");

        let with_cache_marker = json!({
            "messages": [
                {"role": "system", "content": "You are helpful"},
                {"role": "user", "content": [{"type": "text", "text": "first question", "cache_control": {"type": "ephemeral"}}]}
            ]
        });
        let without_marker = json!({
            "messages": [
                {"role": "system", "content": "You are helpful"},
                {"role": "user", "content": [{"type": "text", "text": "first question"}]}
            ]
        });
        assert_eq!(
            go_session_id(&headers, &with_cache_marker),
            go_session_id(&headers, &without_marker)
        );
        let generated = go_session_id(&headers, &json!({"messages": []}));
        assert!(generated.starts_with("ccsw-"));
    }

    #[test]
    fn classifies_retryable_and_non_retryable_errors() {
        let headers = HeaderMap::new();
        assert_eq!(
            classify_upstream_error(
                ProviderId::OpencodeGo,
                StatusCode::UNAUTHORIZED,
                &headers,
                b"{}"
            ),
            UpstreamErrorClass::AuthInvalid
        );
        assert_eq!(
            classify_upstream_error(
                ProviderId::OpencodeGo,
                StatusCode::FORBIDDEN,
                &headers,
                br#"{"type":"error","error":{"type":"EntitlementError"}}"#
            ),
            UpstreamErrorClass::NoEntitlement
        );
        assert_eq!(
            classify_upstream_error(
                ProviderId::OpencodeGo,
                StatusCode::FORBIDDEN,
                &headers,
                b"content policy"
            ),
            UpstreamErrorClass::NonRetryable
        );
        assert_eq!(
            classify_upstream_error(
                ProviderId::CommandCode,
                StatusCode::FORBIDDEN,
                &headers,
                br#"{"error":{"code":"upgrade_required"}}"#
            ),
            UpstreamErrorClass::NoEntitlement
        );
        for code in [
            "content_policy_refused",
            "model_region_unavailable",
            "upstream_refused",
        ] {
            let body = format!(r#"{{"error":{{"code":"{code}"}}}}"#);
            assert_eq!(
                classify_upstream_error(
                    ProviderId::CommandCode,
                    StatusCode::FORBIDDEN,
                    &headers,
                    body.as_bytes()
                ),
                UpstreamErrorClass::NonRetryable
            );
        }
        let mut retry_headers = HeaderMap::new();
        retry_headers.insert(header::RETRY_AFTER, HeaderValue::from_static("17"));
        assert_eq!(
            classify_upstream_error(
                ProviderId::CommandCode,
                StatusCode::TOO_MANY_REQUESTS,
                &retry_headers,
                b"{}"
            ),
            UpstreamErrorClass::RateLimit {
                retry_after_seconds: Some(17)
            }
        );
        assert_eq!(
            classify_upstream_error(
                ProviderId::CommandCode,
                StatusCode::BAD_GATEWAY,
                &headers,
                b"{}"
            ),
            UpstreamErrorClass::RetryableServer
        );
        assert_eq!(
            classify_upstream_error(
                ProviderId::CommandCode,
                StatusCode::BAD_REQUEST,
                &headers,
                b"{}"
            ),
            UpstreamErrorClass::NonRetryable
        );
    }

    #[tokio::test]
    async fn mock_upstream_streams_sse_and_non_stream_passthrough() {
        let (base, captured, handle) = spawn_mock_server(vec![
            MockResponse {
                status: 200,
                headers: vec![(
                    "Content-Type".to_string(),
                    "text/event-stream".to_string(),
                )],
                body: "data: {\"delta\":\"hi\"}\n\ndata: [DONE]\n\n".to_string(),
            },
            json_response(200, r#"{"id":"cmpl-1","choices":[]}"#),
        ]);
        let client = test_client();
        let body = json!({"model": "glm-5.3", "messages": [{"role":"user","content":"hi"}], "stream": true});
        let response = send_upstream_attempt(
            &client,
            &format!("{base}/chat/completions"),
            ProviderId::OpencodeGo,
            "oc_test_key",
            &body,
            Some("ccsw-session-1"),
            Some("text/event-stream"),
        )
        .await
        .unwrap();
        let response = streaming_response(response, ProviderId::OpencodeGo);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap(),
            "text/event-stream"
        );
        assert_eq!(
            response
                .headers()
                .get("x-cc-switch-rotation-provider")
                .unwrap()
                .to_str()
                .unwrap(),
            "opencode-go"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            "data: {\"delta\":\"hi\"}\n\ndata: [DONE]\n\n"
        );

        let response = send_upstream_attempt(
            &client,
            &format!("{base}/chat/completions"),
            ProviderId::CommandCode,
            "cmd_test_key",
            &json!({"model":"deepseek/deepseek-v4.1-flash","messages":[]}),
            Some("ccsw-session-1"),
            None,
        )
        .await
        .unwrap();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            r#"{"id":"cmpl-1","choices":[]}"#
        );
        handle.join().unwrap();
        let requests = captured.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let go_request = requests[0].to_ascii_lowercase();
        assert!(go_request.contains("authorization: bearer oc_test_key"));
        assert!(go_request.contains("x-opencode-session: ccsw-session-1"));
        assert!(go_request.contains("user-agent: cc-switch-opencode-rotation/1.0"));
        let cmd_request = requests[1].to_ascii_lowercase();
        assert!(cmd_request.contains("authorization: bearer cmd_test_key"));
        assert!(cmd_request.contains("commandcode-session-id: ccsw-session-1"));
        assert!(!cmd_request.contains("x-opencode-session"));
    }

    #[tokio::test]
    async fn pre_stream_failover_retries_backup_once_and_non_retryable_does_not() {
        let (primary_base, primary_captured, primary_handle) =
            spawn_mock_server(vec![json_response(429, r#"{"error":{"code":"rate_limit_error"}}"#)]);
        let (backup_base, _backup_captured, backup_handle) =
            spawn_mock_server(vec![json_response(200, r#"{"id":"backup-ok"}"#)]);
        let client = test_client();
        let urls = UpstreamUrls {
            go: format!("{primary_base}/chat/completions"),
            command_code: format!("{backup_base}/chat/completions"),
        };
        let calls = Arc::new(Mutex::new(Vec::<Vec<ProviderId>>::new()));
        let failures = Arc::new(Mutex::new(Vec::<(ProviderId, String, Option<u64>)>::new()));
        let calls_clone = calls.clone();
        let failures_clone = failures.clone();
        let body = json!({"model":"glm-5.3","messages":[{"role":"user","content":"hi"}]});
        let response = execute_chat_with(
            &client,
            "glm-5.3",
            &body,
            &HeaderMap::new(),
            &urls,
            move |_alias, excluded| {
                calls_clone.lock().unwrap().push(excluded.to_vec());
                if excluded.contains(&ProviderId::OpencodeGo) {
                    Ok(SelectedRoute {
                        alias: "glm-5.3".to_string(),
                        provider: ProviderId::CommandCode,
                        upstream_model_id: "zai-org/GLM-5.3".to_string(),
                        reason: SelectionReason::Fallback,
                        is_squeeze: false, omit_reasoning_effort: false,
                    })
                } else {
                    Ok(SelectedRoute {
                        alias: "glm-5.3".to_string(),
                        provider: ProviderId::OpencodeGo,
                        upstream_model_id: "glm-5.3".to_string(),
                        reason: SelectionReason::AutoVolume,
                        is_squeeze: false, omit_reasoning_effort: false,
                    })
                }
            },
            |provider| Ok(format!("test-key-{}", provider.as_str())),
            move |provider, kind, retry| {
                failures_clone.lock().unwrap().push((
                    provider,
                    format!("{kind:?}"),
                    retry,
                ));
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            r#"{"id":"backup-ok"}"#
        );
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert_eq!(calls.lock().unwrap()[1], vec![ProviderId::OpencodeGo]);
        assert_eq!(failures.lock().unwrap().len(), 1);
        assert_eq!(failures.lock().unwrap()[0].0, ProviderId::OpencodeGo);
        assert!(failures.lock().unwrap()[0].1.contains("RateLimit"));
        primary_handle.join().unwrap();
        backup_handle.join().unwrap();
        assert_eq!(primary_captured.lock().unwrap().len(), 1);

        let (bad_base, _bad_captured, bad_handle) =
            spawn_mock_server(vec![json_response(400, r#"{"error":{"message":"bad request"}}"#)]);
        let bad_urls = UpstreamUrls {
            go: format!("{bad_base}/chat/completions"),
            command_code: format!("{backup_base}/chat/completions"),
        };
        let calls = Arc::new(Mutex::new(Vec::<Vec<ProviderId>>::new()));
        let failures = Arc::new(Mutex::new(0usize));
        let calls_clone = calls.clone();
        let failures_clone = failures.clone();
        let response = execute_chat_with(
            &client,
            "glm-5.3",
            &body,
            &HeaderMap::new(),
            &bad_urls,
            move |_alias, excluded| {
                calls_clone.lock().unwrap().push(excluded.to_vec());
                Ok(SelectedRoute {
                    alias: "glm-5.3".to_string(),
                    provider: ProviderId::OpencodeGo,
                    upstream_model_id: "glm-5.3".to_string(),
                    reason: SelectionReason::AutoVolume,
                    is_squeeze: false, omit_reasoning_effort: false,
                })
            },
            |_provider| Ok("test-key".to_string()),
            move |_provider, _kind, _retry| {
                *failures_clone.lock().unwrap() += 1;
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            r#"{"error":{"message":"bad request"}}"#
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(*failures.lock().unwrap(), 0);
        bad_handle.join().unwrap();
    }

    #[tokio::test]
    async fn success_stream_commits_without_retry_and_preserves_error_envelope_shape() {
        let (base, _captured, handle) =
            spawn_mock_server(vec![json_response(200, r#"{"id":"ok"}"#)]);
        let client = test_client();
        let urls = UpstreamUrls {
            go: format!("{base}/chat/completions"),
            command_code: format!("{base}/chat/completions"),
        };
        let resolves = Arc::new(Mutex::new(0usize));
        let resolves_clone = resolves.clone();
        let response = execute_chat_with(
            &client,
            "glm-5.3",
            &json!({"model":"glm-5.3","messages":[]}),
            &HeaderMap::new(),
            &urls,
            move |_alias, _excluded| {
                *resolves_clone.lock().unwrap() += 1;
                Ok(SelectedRoute {
                    alias: "glm-5.3".to_string(),
                    provider: ProviderId::OpencodeGo,
                    upstream_model_id: "glm-5.3".to_string(),
                    reason: SelectionReason::AutoVolume,
                    is_squeeze: false, omit_reasoning_effort: false,
                })
            },
            |_provider| Ok("test-key".to_string()),
            |_provider, _kind, _retry| {},
        )
        .await;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(String::from_utf8(bytes.to_vec()).unwrap(), r#"{"id":"ok"}"#);
        assert_eq!(*resolves.lock().unwrap(), 1);
        handle.join().unwrap();

        let error = error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "quota_exhausted",
            "All providers exhausted",
            Some(42),
        );
        assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            error
                .headers()
                .get(header::RETRY_AFTER)
                .unwrap()
                .to_str()
                .unwrap(),
            "42"
        );
        let bytes = error.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["type"], "rate_limit_error");
        assert_eq!(value["error"]["code"], "quota_exhausted");
        assert_eq!(value["error"]["message"], "All providers exhausted");
    }
}
