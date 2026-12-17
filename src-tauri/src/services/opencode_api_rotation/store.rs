use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

use super::types::{ModelRouteConfig, RotationConfig, RotationSecrets};

pub const CONFIG_FILE_NAME: &str = "opencode-rotation.json";
pub const SECRETS_FILE_NAME: &str = "opencode-rotation-secrets.json";

const BUILTIN_CATALOG_JSON: &str =
    include_str!("../../resources/opencode_rotation_catalog.json");

static BUILTIN_MODELS: OnceLock<Vec<ModelRouteConfig>> = OnceLock::new();

pub fn builtin_models() -> Vec<ModelRouteConfig> {
    BUILTIN_MODELS
        .get_or_init(|| {
            serde_json::from_str::<Vec<ModelRouteConfig>>(BUILTIN_CATALOG_JSON).unwrap_or_else(
                |error| {
                    log::error!("Failed to parse built-in OpenCode rotation catalog: {error}");
                    Vec::new()
                },
            )
        })
        .clone()
}

pub fn builtin_model(alias: &str) -> Option<ModelRouteConfig> {
    builtin_models().into_iter().find(|model| model.alias == alias)
}

#[derive(Debug, Clone)]
pub struct RotationStore {
    pub config_path: PathBuf,
    pub secrets_path: PathBuf,
}

impl RotationStore {
    pub fn default() -> Self {
        Self::new_in(crate::config::get_app_config_dir())
    }

    pub fn new_in(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        Self {
            config_path: dir.join(CONFIG_FILE_NAME),
            secrets_path: dir.join(SECRETS_FILE_NAME),
        }
    }

    pub fn load_config(&self) -> Result<RotationConfig, String> {
        let mut config = match fs::read_to_string(&self.config_path) {
            Ok(text) => serde_json::from_str::<RotationConfig>(&text).map_err(|error| {
                format!(
                    "Failed to parse OpenCode rotation config {}: {error}",
                    self.config_path.display()
                )
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                RotationConfig::default()
            }
            Err(error) => {
                return Err(format!(
                    "Failed to read OpenCode rotation config {}: {error}",
                    self.config_path.display()
                ))
            }
        };

        // Reconcile newly added built-in aliases into existing local configs
        // without overwriting any owner edits to existing rows. Backfill new
        // built-in metadata such as context limits when an existing row lacks it.
        for builtin in builtin_models() {
            if let Some(existing) = config
                .models
                .iter_mut()
                .find(|model| model.alias == builtin.alias)
            {
                if existing.context_limit.is_none() {
                    existing.context_limit = builtin.context_limit;
                }
                if existing.variants.is_none() {
                    existing.variants = builtin.variants;
                }
            } else {
                config.models.push(builtin);
            }
        }
        config
            .validate()
            .map_err(|error| format!("Invalid OpenCode rotation config: {error}"))?;
        Ok(config)
    }

    pub fn save_config(&self, config: &RotationConfig) -> Result<(), String> {
        config
            .validate()
            .map_err(|error| format!("Invalid OpenCode rotation config: {error}"))?;
        let bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("Failed to serialize OpenCode rotation config: {error}"))?;
        crate::config::atomic_write(&self.config_path, &bytes)
            .map_err(|error| format!("Failed to save OpenCode rotation config: {error}"))
    }

    pub fn load_secrets(&self) -> Result<RotationSecrets, String> {
        match fs::read_to_string(&self.secrets_path) {
            Ok(text) => serde_json::from_str::<RotationSecrets>(&text).map_err(|error| {
                format!(
                    "Failed to parse OpenCode rotation secrets {}: {error}",
                    self.secrets_path.display()
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(RotationSecrets::default())
            }
            Err(error) => Err(format!(
                "Failed to read OpenCode rotation secrets {}: {error}",
                self.secrets_path.display()
            )),
        }
    }

    pub fn save_secrets(&self, secrets: &RotationSecrets) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(secrets)
            .map_err(|error| format!("Failed to serialize OpenCode rotation secrets: {error}"))?;
        crate::config::atomic_write_private(&self.secrets_path, &bytes)
            .map_err(|error| format!("Failed to save OpenCode rotation secrets: {error}"))
    }

    pub fn config_file_exists(&self) -> bool {
        self.config_path.exists()
    }

    pub fn secrets_file_exists(&self) -> bool {
        self.secrets_path.exists()
    }

    pub fn read_config_value(&self) -> Result<Option<Value>, String> {
        match fs::read_to_string(&self.config_path) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map(Some)
                .map_err(|error| format!("Failed to parse config value: {error}")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("Failed to read config value: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_api_rotation::types::{
        ProviderId, QuotaWindow, RouteMode, DEFAULT_POLL_SECONDS,
    };

    #[test]
    fn default_config_has_shared_and_single_provider_models() {
        let config = RotationConfig::default();
        assert_eq!(config.version, 1);
        assert_eq!(config.poll_seconds, DEFAULT_POLL_SECONDS);
        assert_eq!(
            config.provider_order,
            vec![ProviderId::OpencodeGo, ProviderId::CommandCode]
        );
        for provider in ProviderId::ALL {
            let floors = config.floors(provider);
            assert_eq!(floors.five_hour, 5);
            assert_eq!(floors.weekly, 5);
            assert_eq!(floors.monthly, 5);
        }

        let glm = config.model("glm-5.3").expect("shared GLM row");
        assert_eq!(glm.mode, RouteMode::Auto);
        assert_eq!(glm.go_model_id.as_deref(), Some("glm-5.3"));
        assert_eq!(glm.cmd_model_id.as_deref(), Some("zai-org/GLM-5.3"));
        assert_eq!(glm.go_monthly_usd, Some(200.0));
        assert_eq!(glm.cmd_monthly_usd, Some(60.0));
        assert_eq!(glm.context_limit, Some(1_000_000));
        assert!(glm.visible && glm.builtin);
        assert_eq!(
            config.model("deepseek-v4.1-flash").unwrap().context_limit,
            Some(1_000_000)
        );
        assert_eq!(
            config.model("grok-4.7").unwrap().context_limit,
            Some(500_000)
        );
        assert_eq!(
            config.model("qwen-3.6-plus-cmd").unwrap().context_limit,
            Some(200_000)
        );
        assert_eq!(
            config.model("deepseek-v4.1-flash").unwrap().variants,
            Some(vec!["low".into(), "high".into(), "max".into()])
        );
        assert_eq!(
            config.model("deepseek-v4-pro").unwrap().variants,
            Some(vec!["high".into(), "max".into()])
        );
        assert_eq!(
            config.model("kimi-k3").unwrap().variants,
            Some(vec!["max".into()])
        );
        assert_eq!(
            config.model("grok-4.7").unwrap().variants,
            Some(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into()
            ])
        );
        assert!(config
            .model("deepseek-v4-flash-latest-cmd")
            .unwrap()
            .variants
            .is_none());
        assert!(config
            .models
            .iter()
            .all(|model| model.context_limit.is_some_and(|limit| limit > 0)));

        let glm_only = config.model("glm-5.2-cmd").expect("cmd-only GLM row");
        assert_eq!(glm_only.mode, RouteMode::CmdOnly);
        assert!(glm_only.go_model_id.is_none());
        assert_eq!(glm_only.cmd_model_id.as_deref(), Some("zai-org/GLM-5.2"));
        assert_eq!(glm_only.cmd_monthly_usd, Some(70.0));
        assert!(glm_only.display_name.contains("Command Code only"));

        let longcat = config.model("longcat-2.5-go").expect("go-only row");
        assert_eq!(longcat.mode, RouteMode::GoOnly);
        assert!(longcat.cmd_model_id.is_none());
        assert_eq!(longcat.go_model_id.as_deref(), Some("longcat-2.5"));
        assert_eq!(longcat.go_monthly_usd, Some(60.0));
        assert!(longcat.display_name.contains("OpenCode Go only"));

        let gemini = config
            .model("gemini-4-argon-go")
            .expect("unverified GOAT candidate stays Go-only");
        assert_eq!(gemini.mode, RouteMode::GoOnly);

        let mut aliases = std::collections::HashSet::new();
        for model in &config.models {
            assert!(aliases.insert(model.alias.clone()), "duplicate alias");
            if model.alias.ends_with("-cmd") {
                assert!(model.go_model_id.is_none());
                assert_eq!(model.mode, RouteMode::CmdOnly);
            }
            if model.alias.ends_with("-go") {
                assert!(model.cmd_model_id.is_none());
                assert_eq!(model.mode, RouteMode::GoOnly);
            }
        }
        assert_eq!(config.models.len(), 69);
        assert!(!config.models.iter().any(|model| model.alias == "gemini-4-argon"));
        assert!(!config.models.iter().any(|model| {
            matches!(
                model.alias.as_str(),
                "beam-contributor-go"
                    | "iceman-contributor-free-go"
                    | "subq-savant-1.4-free-go"
            )
        }));
        assert!(config.model("subq-savant-1.4-cmd").is_some());
    }

    #[test]
    fn config_round_trip_and_catalog_reconciliation_adds_new_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let store = RotationStore::new_in(dir.path());
        let mut config = store.load_config().unwrap();
        assert_eq!(config.models.len(), 69);

        let floors = &mut config
            .providers
            .get_mut(ProviderId::OpencodeGo)
            .floors;
        floors.set(QuotaWindow::Weekly, 11).unwrap();
        let glm = config.model_mut("glm-5.3").unwrap();
        glm.go_monthly_usd = Some(250.0);
        glm.mode = RouteMode::GoFirst;
        glm.context_limit = None;
        glm.variants = None;
        config.model_mut("glm-5.4").unwrap().context_limit = Some(900_000);
        config.model_mut("glm-5.4").unwrap().variants = Some(vec!["custom".into()]);
        config.models.retain(|model| model.alias != "step-5");
        store.save_config(&config).unwrap();

        let loaded = store.load_config().unwrap();
        assert_eq!(loaded.floors(ProviderId::OpencodeGo).weekly, 11);
        let loaded_glm = loaded.model("glm-5.3").unwrap();
        assert_eq!(loaded_glm.go_monthly_usd, Some(250.0));
        assert_eq!(loaded_glm.mode, RouteMode::GoFirst);
        assert_eq!(loaded_glm.context_limit, Some(1_000_000));
        assert_eq!(
            loaded_glm.variants,
            Some(vec!["low".into(), "high".into(), "max".into()])
        );
        assert_eq!(
            loaded.model("glm-5.4").unwrap().context_limit,
            Some(900_000)
        );
        assert_eq!(
            loaded.model("glm-5.4").unwrap().variants,
            Some(vec!["custom".into()])
        );
        let reconciled = loaded.model("step-5").expect("missing built-in re-added");
        assert!(reconciled.builtin);
        assert_eq!(reconciled.mode, RouteMode::Auto);
    }

    #[test]
    fn secrets_save_uses_private_permissions_and_config_never_contains_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = RotationStore::new_in(dir.path());
        let config = RotationConfig::default();
        store.save_config(&config).unwrap();

        let mut secrets = RotationSecrets::default();
        let secret = "sk-opencode-go-test-secret-0123456789";
        secrets.set(ProviderId::OpencodeGo, Some(secret));
        store.save_secrets(&secrets).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&store.secrets_path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let loaded = store.load_secrets().unwrap();
        assert_eq!(loaded.get(ProviderId::OpencodeGo), secret);
        assert_eq!(loaded.get(ProviderId::CommandCode), "");
        let config_text = fs::read_to_string(&store.config_path).unwrap();
        assert!(!config_text.contains(secret));
        let value = store.read_config_value().unwrap().unwrap();
        assert!(!value.to_string().contains(secret));
    }

    #[test]
    fn invalid_configs_are_rejected() {
        let base = RotationConfig::default();

        let mut bad_floor = base.clone();
        bad_floor
            .providers
            .get_mut(ProviderId::OpencodeGo)
            .floors
            .five_hour = 100;
        assert!(bad_floor.validate().is_err());

        let mut duplicate = base.clone();
        duplicate.models.push(duplicate.models[0].clone());
        assert!(duplicate.validate().is_err());

        let mut missing_ids = base.clone();
        missing_ids.model_mut("glm-5.3").unwrap().go_model_id = Some("  ".to_string());
        missing_ids.model_mut("glm-5.3").unwrap().cmd_model_id = None;
        assert!(missing_ids.validate().is_err());

        let mut locked_mode = base.clone();
        locked_mode.model_mut("glm-5.2-cmd").unwrap().mode = RouteMode::Auto;
        assert!(locked_mode.validate().is_err());

        let mut bad_volume = base.clone();
        bad_volume.model_mut("glm-5.3").unwrap().go_monthly_usd = Some(-1.0);
        assert!(bad_volume.validate().is_err());

        let mut empty_variants = base.clone();
        empty_variants.model_mut("glm-5.3").unwrap().variants = Some(vec![]);
        assert!(empty_variants.validate().is_err());

        let mut duplicate_variants = base.clone();
        duplicate_variants.model_mut("glm-5.3").unwrap().variants =
            Some(vec!["max".into(), "max".into()]);
        assert!(duplicate_variants.validate().is_err());

        let mut blank_variant = base.clone();
        blank_variant.model_mut("glm-5.3").unwrap().variants = Some(vec![" ".into()]);
        assert!(blank_variant.validate().is_err());

        let mut bad_order = base.clone();
        bad_order.provider_order = vec![ProviderId::OpencodeGo, ProviderId::OpencodeGo];
        assert!(bad_order.validate().is_err());

        let mut bad_poll = base;
        bad_poll.poll_seconds = 1;
        assert!(bad_poll.validate().is_err());
    }
}
