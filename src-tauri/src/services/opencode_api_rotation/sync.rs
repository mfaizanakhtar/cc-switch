use serde_json::{json, Map, Value};

use super::types::RotationConfig;

pub const ROLLING_PROVIDER_ID: &str = "cc-switch-rolling";
pub const ROLLING_PROVIDER_PLACEHOLDER_KEY: &str = "cc-switch-local";
pub const ROLLING_DEFAULT_OUTPUT_LIMIT: u64 = 32_000;

pub fn proxy_base_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/rolling/v1")
}

pub fn opencode_config_path_display() -> String {
    crate::opencode_config::get_opencode_config_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.config/opencode/opencode.json".to_string())
}

pub fn build_provider_config(config: &RotationConfig, port: u16) -> Result<Value, String> {
    let mut models = Map::new();
    for model in &config.models {
        if !model.visible
            || config
                .provider_lock
                .is_some_and(|locked| !model.supports_provider(locked))
        {
            continue;
        }
        if model.alias.trim().is_empty()
            || (model.go_model_id().is_none() && model.cmd_model_id().is_none())
        {
            continue;
        }
        let mut entry = json!({
            "name": model.display_name,
            "reasoning": true
        });
        if let Some(context) = model.context_limit {
            entry["limit"] = json!({
                "context": context,
                "output": ROLLING_DEFAULT_OUTPUT_LIMIT
            });
        }
        if let Some(variants) = &model.variants {
            let mut variant_map = Map::new();
            for variant in variants {
                variant_map.insert(variant.clone(), json!({ "reasoningEffort": variant }));
            }
            entry["variants"] = Value::Object(variant_map);
        } else {
            // OpenCode synthesizes generic low/medium/high variants when a
            // reasoning model has no controls. Those variants become an
            // unsupported `reasoning_effort` body field for Command Code
            // models, so declare reasoning without any variant controls.
            entry["capabilities"] = json!({
                "reasoning": { "supported": true }
            });
        }
        models.insert(model.alias.clone(), entry);
    }
    if models.is_empty() {
        return Err("No visible models to sync to OpenCode".to_string());
    }

    Ok(json!({
        "npm": "@ai-sdk/openai-compatible",
        "name": "CC Switch Rolling",
        "options": {
            "baseURL": proxy_base_url(port),
            "apiKey": ROLLING_PROVIDER_PLACEHOLDER_KEY,
            "setCacheKey": true
        },
        "models": Value::Object(models)
    }))
}

pub fn sync_provider_to_opencode(config: &RotationConfig) -> Result<(), String> {
    let port = crate::proxy::http_client::get_proxy_port();
    let provider = build_provider_config(config, port)?;
    crate::opencode_config::sync_provider_entry(ROLLING_PROVIDER_ID, &provider)
        .map_err(|error| format!("Failed to sync cc-switch-rolling to OpenCode: {error}"))
}

pub fn remove_provider_from_opencode() -> Result<(), String> {
    crate::opencode_config::remove_provider(ROLLING_PROVIDER_ID)
        .map_err(|error| format!("Failed to remove cc-switch-rolling from OpenCode: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_provider_config_lists_visible_models_and_placeholder_key() {
        let mut config = RotationConfig::default();
        config.model_mut("step-5").unwrap().visible = false;
        let value = build_provider_config(&config, 15721).unwrap();
        assert_eq!(value["npm"], "@ai-sdk/openai-compatible");
        assert_eq!(value["name"], "CC Switch Rolling");
        assert_eq!(
            value["options"]["baseURL"],
            "http://127.0.0.1:15721/rolling/v1"
        );
        assert_eq!(value["options"]["apiKey"], ROLLING_PROVIDER_PLACEHOLDER_KEY);
        assert_eq!(value["options"]["setCacheKey"], true);
        assert_eq!(value["models"]["glm-5.3"]["name"], "GLM-5.3");
        assert_eq!(value["models"]["glm-5.3"]["reasoning"], true);
        assert_eq!(
            value["models"]["deepseek-v4.1-flash"]["limit"],
            json!({"context": 1_000_000, "output": 32_000})
        );
        assert_eq!(
            value["models"]["grok-4.7"]["limit"],
            json!({"context": 500_000, "output": 32_000})
        );
        assert_eq!(
            value["models"]["deepseek-v4.1-flash"]["variants"],
            json!({
                "low": {"reasoningEffort": "low"},
                "high": {"reasoningEffort": "high"},
                "max": {"reasoningEffort": "max"}
            })
        );
        assert_eq!(
            value["models"]["deepseek-v4-pro"]["variants"],
            json!({
                "high": {"reasoningEffort": "high"},
                "max": {"reasoningEffort": "max"}
            })
        );
        assert!(value["models"]["glm-5.2-cmd"].get("variants").is_none());
        assert_eq!(
            value["models"]["glm-5.2-cmd"]["capabilities"],
            json!({"reasoning": {"supported": true}})
        );
        assert_eq!(
            value["models"]["glm-5.2-cmd"]["name"],
            "GLM-5.2 (Command Code only)"
        );
        assert_eq!(
            value["models"]["longcat-2.5-go"]["name"],
            "LongCat-2.5 (OpenCode Go only)"
        );
        assert!(value["models"].get("step-5").is_none());
        assert!(value["models"].get("glm-5.1").is_none());
        assert!(value.to_string().contains("cc-switch-local"));
        assert_eq!(proxy_base_url(15722), "http://127.0.0.1:15722/rolling/v1");
    }

    #[test]
    fn build_provider_config_rejects_empty_visible_catalog() {
        let mut config = RotationConfig::default();
        for model in &mut config.models {
            model.visible = false;
        }
        assert!(build_provider_config(&config, 15721)
            .unwrap_err()
            .contains("No visible models"));
    }

    #[test]
    fn build_provider_config_hides_models_unsupported_by_provider_lock() {
        let mut config = RotationConfig::default();
        config.provider_lock = Some(crate::services::opencode_api_rotation::ProviderId::OpencodeGo);
        let value = build_provider_config(&config, 15721).unwrap();
        let models = value["models"].as_object().unwrap();
        assert!(models.contains_key("deepseek-v4.1-flash"));
        assert!(models.contains_key("longcat-2.5-go"));
        assert!(!models.contains_key("glm-5.2-cmd"));

        config.provider_lock =
            Some(crate::services::opencode_api_rotation::ProviderId::CommandCode);
        let value = build_provider_config(&config, 15721).unwrap();
        let models = value["models"].as_object().unwrap();
        assert!(models.contains_key("deepseek-v4.1-flash"));
        assert!(models.contains_key("glm-5.2-cmd"));
        assert!(!models.contains_key("longcat-2.5-go"));
    }

    #[test]
    fn provider_config_contains_only_placeholder_not_real_secret() {
        let config = RotationConfig::default();
        let value = build_provider_config(&config, 15721).unwrap();
        let text = value.to_string();
        assert!(text.contains("cc-switch-local"));
        assert!(!text.contains("oc_sk_"));
        assert!(!text.contains("Bearer "));
    }
}
