use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use super::policy::{self, EffectiveProvider, PolicyContext, SelectionError};
use super::store::{builtin_model, RotationStore};
use super::sync;
use super::types::{
    KeyState, ModelLastRoute, ModelStatus, OpenCodeSyncInfo, ProviderId, ProviderQuotaSnapshot,
    ProviderState, ProviderStatus, QuotaWindow, RotationConfig, RotationSecrets, RotationStatus,
    RotationSummaryState, RouteMode, SelectionReason, StickyExhaustion,
};

const RATE_LIMIT_COOLDOWN_SECONDS: u64 = 30;
const MAX_RATE_LIMIT_COOLDOWN_SECONDS: u64 = 3600;
const FAST_POLL_SECONDS: u64 = 15;

pub(crate) fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFailureKind {
    InvalidAuth,
    NoEntitlement,
    RateLimit,
    ServerError,
    TransportError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    Disabled,
    Paused,
    UnknownModel(String),
    NoUsableProvider(String),
    AllExhausted(String),
    Config(String),
}

impl RouteError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled => "rotation_disabled",
            Self::Paused => "rotation_paused",
            Self::UnknownModel(_) => "model_not_found",
            Self::NoUsableProvider(_) => "provider_unavailable",
            Self::AllExhausted(_) => "quota_exhausted",
            Self::Config(_) => "rotation_config_error",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Disabled => "OpenCode API rotation is disabled in CC Switch.".to_string(),
            Self::Paused => "OpenCode API rotation is paused in CC Switch.".to_string(),
            Self::UnknownModel(message)
            | Self::NoUsableProvider(message)
            | Self::AllExhausted(message)
            | Self::Config(message) => message.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedRoute {
    pub alias: String,
    pub provider: ProviderId,
    pub upstream_model_id: String,
    pub reason: SelectionReason,
    pub is_squeeze: bool,
    /// Command Code rejects OpenCode's `reasoning_effort` extension on model
    /// families without known reasoning variants; omit it for those routes.
    pub omit_reasoning_effort: bool,
}

pub struct RotationManager {
    store: RotationStore,
    config: RotationConfig,
    secrets: RotationSecrets,
    quota: HashMap<ProviderId, ProviderQuotaSnapshot>,
    key_states: HashMap<ProviderId, KeyState>,
    key_errors: HashMap<ProviderId, String>,
    sticky_exhausted: HashMap<ProviderId, StickyExhaustion>,
    cooldowns: HashMap<ProviderId, i64>,
    sticky_selection: HashMap<String, ProviderId>,
    last_routes: HashMap<String, ModelLastRoute>,
    last_decision_at: Option<i64>,
    last_switch_at: Option<i64>,
    last_error: Option<String>,
    sync_synced: bool,
    sync_removed: bool,
    sync_last_synced_at: Option<i64>,
    sync_error: Option<String>,
    prev_normal: HashMap<ProviderId, bool>,
}

impl RotationManager {
    pub fn load_default() -> Result<Self, String> {
        Self::new_with_store(RotationStore::default())
    }

    pub fn new_with_store(store: RotationStore) -> Result<Self, String> {
        let config = store.load_config()?;
        let secrets = store.load_secrets()?;
        let mut key_states = HashMap::new();
        let mut quota = HashMap::new();
        for provider in ProviderId::ALL {
            let configured = !secrets.get(provider).trim().is_empty();
            key_states.insert(
                provider,
                if configured {
                    KeyState::Untested
                } else {
                    KeyState::Missing
                },
            );
            quota.insert(provider, ProviderQuotaSnapshot::default());
        }
        Ok(Self {
            store,
            config,
            secrets,
            quota,
            key_states,
            key_errors: HashMap::new(),
            sticky_exhausted: HashMap::new(),
            cooldowns: HashMap::new(),
            sticky_selection: HashMap::new(),
            last_routes: HashMap::new(),
            last_decision_at: None,
            last_switch_at: None,
            last_error: None,
            sync_synced: false,
            sync_removed: false,
            sync_last_synced_at: None,
            sync_error: None,
            prev_normal: HashMap::new(),
        })
    }

    pub fn config(&self) -> &RotationConfig {
        &self.config
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn keys_configured(&self) -> Vec<ProviderId> {
        ProviderId::ALL
            .into_iter()
            .filter(|provider| !self.secrets.get(*provider).trim().is_empty())
            .collect()
    }

    pub fn secret_key(&self, provider: ProviderId) -> String {
        self.secrets.get(provider).to_string()
    }

    fn key_state(&self, provider: ProviderId) -> KeyState {
        self.key_states
            .get(&provider)
            .copied()
            .unwrap_or(KeyState::Missing)
    }

    fn effective_providers(&self, now: i64) -> HashMap<ProviderId, EffectiveProvider> {
        let mut providers = HashMap::new();
        for provider in ProviderId::ALL {
            let quota = self.quota.get(&provider).cloned().unwrap_or_default();
            let sticky = self
                .sticky_exhausted
                .get(&provider)
                .cloned()
                .unwrap_or_default();
            let cooldown_until = self.cooldowns.get(&provider).copied();
            let effective = policy::evaluate_provider(
                provider,
                self.key_state(provider).usable(),
                self.config.floors(provider),
                &quota,
                &sticky,
                cooldown_until,
                now,
            );
            providers.insert(provider, effective);
        }
        providers
    }

    pub fn status(&self, now: i64) -> RotationStatus {
        let effective = self.effective_providers(now);
        let mut providers = Vec::with_capacity(ProviderId::ALL.len());
        for provider in ProviderId::ALL {
            let provider_effective = effective.get(&provider).cloned().unwrap_or(
                EffectiveProvider {
                    id: provider,
                    key_usable: false,
                    normal_eligible: false,
                    squeeze_eligible: false,
                    normal_headroom: None,
                    squeeze_headroom: None,
                    exhausted_until: None,
                    cooldown_until: None,
                    has_known_windows: false,
                    has_unknown_windows: false,
                },
            );
            let key_state = self.key_state(provider);
            let key_configured = !self.secrets.get(provider).trim().is_empty();
            let key_error = self.key_errors.get(&provider).cloned();
            let cooldown_until = provider_effective.cooldown_until;
            let state = if !key_state.usable() {
                ProviderState::Unavailable
            } else if cooldown_until.is_some() {
                ProviderState::Cooldown
            } else if !provider_effective.has_known_windows {
                ProviderState::Unknown
            } else if provider_effective.normal_eligible {
                ProviderState::Normal
            } else if provider_effective.squeeze_eligible {
                ProviderState::Squeeze
            } else {
                ProviderState::Exhausted
            };
            providers.push(ProviderStatus {
                id: provider,
                label: provider.label().to_string(),
                key_configured,
                key_state,
                key_error,
                floors: self.config.floors(provider),
                quota: self.quota.get(&provider).cloned().unwrap_or_default(),
                normal_eligible: provider_effective.normal_eligible,
                squeeze_eligible: provider_effective.squeeze_eligible,
                normal_headroom: provider_effective.normal_headroom,
                squeeze_headroom: provider_effective.squeeze_headroom,
                state,
                exhausted_until: provider_effective.exhausted_until,
                cooldown_until,
                priority: (self.config.provider_rank(provider) + 1).min(u8::MAX as usize) as u8,
            });
        }

        let models = self
            .config
            .models
            .iter()
            .map(|model| {
                let route_only = model.route_only_provider();
                let auto_preferred_provider = if model.mode == RouteMode::Auto {
                    policy::auto_preferred_provider(model)
                } else {
                    None
                };
                ModelStatus {
                    alias: model.alias.clone(),
                    display_name: model.display_name.clone(),
                    go_model_id: model.go_model_id.clone(),
                    cmd_model_id: model.cmd_model_id.clone(),
                    go_monthly_usd: model.go_monthly_usd,
                    cmd_monthly_usd: model.cmd_monthly_usd,
                    mode: model.mode,
                    visible: model.visible,
                    builtin: model.builtin,
                    route_only,
                    auto_preferred_provider,
                    last_route: self.last_routes.get(&model.alias).cloned(),
                }
            })
            .collect();

        let summary_providers: Vec<&EffectiveProvider> = effective
            .values()
            .filter(|provider| {
                self.config
                    .provider_lock
                    .is_none_or(|locked| provider.id == locked)
            })
            .collect();
        let summary_state = if !self.config.enabled {
            RotationSummaryState::Disabled
        } else if self.config.paused {
            RotationSummaryState::Paused
        } else if summary_providers
            .iter()
            .any(|provider| provider.normal_eligible)
        {
            RotationSummaryState::Active
        } else if summary_providers
            .iter()
            .any(|provider| provider.squeeze_eligible)
        {
            RotationSummaryState::Squeeze
        } else {
            RotationSummaryState::Exhausted
        };

        let mut next_reset: Option<i64> = None;
        for provider in ProviderId::ALL {
            let Some(quota) = self.quota.get(&provider) else {
                continue;
            };
            for window in [
                QuotaWindow::FiveHour,
                QuotaWindow::Weekly,
                QuotaWindow::Monthly,
            ] {
                if let Some(reset) = quota.window(window).and_then(|value| value.resets_at) {
                    if reset > now && next_reset.is_none_or(|current| reset < current) {
                        next_reset = Some(reset);
                    }
                }
            }
        }

        RotationStatus {
            enabled: self.config.enabled,
            paused: self.config.paused,
            proxy_running: false,
            poll_seconds: self.config.poll_seconds,
            provider_order: self.config.provider_order.clone(),
            provider_lock: self.config.provider_lock,
            providers,
            models,
            opencode_sync: OpenCodeSyncInfo {
                synced: self.sync_synced,
                removed: self.sync_removed,
                path: sync::opencode_config_path_display(),
                proxy_base_url: sync::proxy_base_url(crate::proxy::http_client::get_proxy_port()),
                last_synced_at: self.sync_last_synced_at,
                last_error: self.sync_error.clone(),
            },
            last_decision_at: self.last_decision_at,
            last_switch_at: self.last_switch_at,
            last_error: self.last_error.clone(),
            summary_state,
            next_reset,
        }
    }

    pub fn poll_delay_seconds(&self, now: i64) -> u64 {
        let base = self
            .config
            .poll_seconds
            .clamp(super::types::MIN_POLL_SECONDS, super::types::MAX_POLL_SECONDS);
        if !self.config.enabled {
            return base.max(30);
        }
        let near = ProviderId::ALL.into_iter().any(|provider| {
            let Some(quota) = self.quota.get(&provider) else {
                return false;
            };
            let floors = self.config.floors(provider);
            for window in [
                QuotaWindow::FiveHour,
                QuotaWindow::Weekly,
                QuotaWindow::Monthly,
            ] {
                let Some(snapshot) = quota.window(window) else {
                    continue;
                };
                let floor = f64::from(floors.get(window));
                if let Some(remaining) = snapshot.remaining_percent {
                    if remaining > floor && remaining <= floor + 10.0 {
                        return true;
                    }
                }
                if let Some(reset) = snapshot.resets_at {
                    if reset > now && reset - now <= 120_000 {
                        return true;
                    }
                }
            }
            false
        });
        if near {
            base.min(FAST_POLL_SECONDS)
        } else {
            base
        }
    }

    fn mutate_config(
        &mut self,
        mutate: impl FnOnce(&mut RotationConfig) -> Result<(), String>,
    ) -> Result<(), String> {
        let previous = self.config.clone();
        let mut next = previous.clone();
        mutate(&mut next)?;
        next.validate()?;
        self.store.save_config(&next)?;
        self.config = next;
        if self.config.sync_to_opencode {
            let _ = self.attempt_sync();
        }
        Ok(())
    }

    fn attempt_sync(&mut self) -> Result<(), String> {
        match sync::sync_provider_to_opencode(&self.config) {
            Ok(()) => {
                self.sync_synced = true;
                self.sync_removed = false;
                self.sync_last_synced_at = Some(now_millis());
                self.sync_error = None;
                Ok(())
            }
            Err(error) => {
                self.sync_synced = false;
                self.sync_error = Some(error.clone());
                Err(error)
            }
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.mutate_config(|config| {
            config.enabled = enabled;
            Ok(())
        })
    }

    pub fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        self.mutate_config(|config| {
            config.paused = paused;
            Ok(())
        })
    }

    pub fn set_floor(
        &mut self,
        provider: ProviderId,
        window: QuotaWindow,
        percent: u8,
    ) -> Result<(), String> {
        self.mutate_config(|config| {
            config
                .providers
                .get_mut(provider)
                .floors
                .set(window, percent)
        })
    }

    pub fn set_provider_order(&mut self, order: Vec<ProviderId>) -> Result<(), String> {
        if order.len() != 2
            || !order.contains(&ProviderId::OpencodeGo)
            || !order.contains(&ProviderId::CommandCode)
        {
            return Err(
                "Provider priority must contain opencode-go and command-code exactly once"
                    .to_string(),
            );
        }
        self.mutate_config(|config| {
            config.provider_order = order;
            Ok(())
        })?;
        self.sticky_selection.clear();
        Ok(())
    }

    pub fn set_provider_lock(&mut self, provider: Option<ProviderId>) -> Result<(), String> {
        self.mutate_config(|config| {
            config.provider_lock = provider;
            Ok(())
        })?;
        self.sticky_selection.clear();
        Ok(())
    }

    pub fn set_model_mode(&mut self, alias: &str, mode: RouteMode) -> Result<(), String> {
        self.mutate_config(|config| {
            let model = config
                .model_mut(alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            if let Some(provider) = model.route_only_provider() {
                let required = match provider {
                    ProviderId::OpencodeGo => RouteMode::GoOnly,
                    ProviderId::CommandCode => RouteMode::CmdOnly,
                };
                if mode != required {
                    return Err(format!(
                        "Route-only model '{alias}' is locked to mode '{}'",
                        required.as_str()
                    ));
                }
            }
            model.mode = mode;
            Ok(())
        })?;
        self.sticky_selection.remove(alias);
        Ok(())
    }

    pub fn set_model_visible(&mut self, alias: &str, visible: bool) -> Result<(), String> {
        self.mutate_config(|config| {
            let model = config
                .model_mut(alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            model.visible = visible;
            Ok(())
        })?;
        Ok(())
    }

    pub fn set_model_volume(
        &mut self,
        provider: ProviderId,
        alias: &str,
        monthly_usd: Option<f64>,
    ) -> Result<(), String> {
        if let Some(value) = monthly_usd {
            if !value.is_finite() || value < 0.0 {
                return Err(
                    "Published monthly volume must be a finite non-negative number".to_string(),
                );
            }
        }
        self.mutate_config(|config| {
            let model = config
                .model_mut(alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            match provider {
                ProviderId::OpencodeGo => model.go_monthly_usd = monthly_usd,
                ProviderId::CommandCode => model.cmd_monthly_usd = monthly_usd,
            }
            Ok(())
        })?;
        self.sticky_selection.remove(alias);
        Ok(())
    }

    pub fn reset_model_volume(
        &mut self,
        provider: ProviderId,
        alias: &str,
    ) -> Result<(), String> {
        let builtin = builtin_model(alias)
            .ok_or_else(|| format!("Model '{alias}' is not a built-in model"))?;
        let builtin_value = match provider {
            ProviderId::OpencodeGo => builtin.go_monthly_usd,
            ProviderId::CommandCode => builtin.cmd_monthly_usd,
        };
        self.mutate_config(|config| {
            let model = config
                .model_mut(alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            match provider {
                ProviderId::OpencodeGo => model.go_monthly_usd = builtin_value,
                ProviderId::CommandCode => model.cmd_monthly_usd = builtin_value,
            }
            Ok(())
        })?;
        self.sticky_selection.remove(alias);
        Ok(())
    }

    pub fn update_model(
        &mut self,
        alias: &str,
        display_name: &str,
        go_model_id: Option<String>,
        cmd_model_id: Option<String>,
    ) -> Result<(), String> {
        let display_name = display_name.trim();
        if display_name.is_empty() {
            return Err("Model display name cannot be empty".to_string());
        }
        let go_model_id = go_model_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let cmd_model_id = cmd_model_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if go_model_id.is_none() && cmd_model_id.is_none() {
            return Err("A model must keep at least one provider model ID".to_string());
        }
        self.mutate_config(|config| {
            let model = config
                .model_mut(alias)
                .ok_or_else(|| format!("Unknown model '{alias}'"))?;
            model.display_name = display_name.to_string();
            model.go_model_id = go_model_id.clone();
            model.cmd_model_id = cmd_model_id.clone();
            if go_model_id.is_some() && cmd_model_id.is_none() {
                model.mode = RouteMode::GoOnly;
            } else if go_model_id.is_none() && cmd_model_id.is_some() {
                model.mode = RouteMode::CmdOnly;
            }
            Ok(())
        })?;
        self.sticky_selection.remove(alias);
        Ok(())
    }

    pub fn save_secret_key(&mut self, provider: ProviderId, key: &str) -> Result<(), String> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err("API key cannot be empty".to_string());
        }
        if trimmed.chars().count() > 4096 {
            return Err("API key is too long".to_string());
        }
        if trimmed.chars().any(char::is_control) {
            return Err("API key contains control characters".to_string());
        }
        let previous = self.secrets.clone();
        self.secrets.set(provider, Some(trimmed));
        if let Err(error) = self.store.save_secrets(&self.secrets) {
            self.secrets = previous;
            return Err(error);
        }
        self.key_states.insert(provider, KeyState::Untested);
        self.key_errors.remove(&provider);
        self.quota
            .insert(provider, ProviderQuotaSnapshot::default());
        self.sticky_exhausted.remove(&provider);
        self.cooldowns.remove(&provider);
        self.sticky_selection.retain(|_, selected| *selected != provider);
        self.prev_normal.remove(&provider);
        Ok(())
    }

    pub fn clear_secret_key(&mut self, provider: ProviderId) -> Result<(), String> {
        let previous = self.secrets.clone();
        self.secrets.set(provider, None);
        if let Err(error) = self.store.save_secrets(&self.secrets) {
            self.secrets = previous;
            return Err(error);
        }
        self.key_states.insert(provider, KeyState::Missing);
        self.key_errors.remove(&provider);
        self.quota
            .insert(provider, ProviderQuotaSnapshot::default());
        self.sticky_exhausted.remove(&provider);
        self.cooldowns.remove(&provider);
        self.sticky_selection.retain(|_, selected| *selected != provider);
        self.prev_normal.remove(&provider);
        Ok(())
    }

    pub fn apply_quota_success(
        &mut self,
        provider: ProviderId,
        mut snapshot: ProviderQuotaSnapshot,
        now: i64,
    ) {
        snapshot.polled_at = Some(now);
        snapshot.last_success_at = Some(now);
        snapshot.stale = false;
        snapshot.last_error = None;
        self.quota.insert(provider, snapshot);
        self.key_states.insert(provider, KeyState::Valid);
        self.key_errors.remove(&provider);

        let quota = self
            .quota
            .get(&provider)
            .cloned()
            .unwrap_or_default();
        let sticky = self.sticky_exhausted.entry(provider).or_default();
        for window in [
            QuotaWindow::FiveHour,
            QuotaWindow::Weekly,
            QuotaWindow::Monthly,
        ] {
            let Some(snapshot_window) = quota.window(window) else {
                if sticky.get(window).is_some_and(|until| now >= until) {
                    sticky.set(window, None);
                }
                continue;
            };
            if snapshot_window.exhausted {
                let reset = snapshot_window
                    .resets_at
                    .filter(|until| *until > now)
                    .or_else(|| sticky.get(window).filter(|until| *until > now));
                if let Some(reset) = reset {
                    sticky.set(window, Some(reset));
                }
            } else if sticky.get(window).is_some_and(|until| now >= until) {
                sticky.set(window, None);
            }
        }
        if self
            .cooldowns
            .get(&provider)
            .is_some_and(|until| *until <= now)
        {
            self.cooldowns.remove(&provider);
        }

        let new_effective = self.effective_providers(now);
        for provider_id in ProviderId::ALL {
            let new_normal = new_effective
                .get(&provider_id)
                .is_some_and(|state| state.normal_eligible);
            let old_normal = self.prev_normal.insert(provider_id, new_normal);
            if old_normal == Some(false) && new_normal {
                self.sticky_selection.clear();
            } else if old_normal == Some(true) && !new_normal {
                self.sticky_selection
                    .retain(|_, selected| *selected != provider_id);
            }
        }
    }

    pub fn apply_quota_auth_error(
        &mut self,
        provider: ProviderId,
        state: KeyState,
        message: String,
        now: i64,
    ) {
        self.key_states.insert(provider, state);
        self.key_errors.insert(provider, message.clone());
        let quota = self.quota.entry(provider).or_default();
        quota.polled_at = Some(now);
        quota.stale = true;
        quota.last_error = Some(message.clone());
        self.last_error = Some(message);
        self.sticky_selection
            .retain(|_, selected| *selected != provider);
        self.prev_normal.insert(provider, false);
    }

    pub fn apply_quota_error(&mut self, provider: ProviderId, message: String, now: i64) {
        let current = self.key_state(provider);
        if matches!(
            current,
            KeyState::Untested | KeyState::Missing | KeyState::Error
        ) {
            self.key_states.insert(provider, KeyState::Error);
            self.key_errors.insert(provider, message.clone());
            self.sticky_selection
                .retain(|_, selected| *selected != provider);
            self.prev_normal.insert(provider, false);
        }
        let quota = self.quota.entry(provider).or_default();
        quota.polled_at = Some(now);
        quota.stale = true;
        quota.last_error = Some(message.clone());
        self.last_error = Some(message);
    }

    pub fn record_failure(
        &mut self,
        provider: ProviderId,
        kind: UpstreamFailureKind,
        retry_after_seconds: Option<u64>,
        now: i64,
    ) {
        match kind {
            UpstreamFailureKind::InvalidAuth => {
                let message = format!("{} API key is invalid (HTTP 401)", provider.label());
                self.apply_quota_auth_error(provider, KeyState::InvalidAuth, message, now);
            }
            UpstreamFailureKind::NoEntitlement => {
                let message = match provider {
                    ProviderId::OpencodeGo => {
                        "OpenCode Go subscription required for this API key (HTTP 403)".to_string()
                    }
                    ProviderId::CommandCode => {
                        "Command Code GOAT/Pro/Max API access required for this API key (HTTP 403)"
                            .to_string()
                    }
                };
                self.apply_quota_auth_error(provider, KeyState::NoEntitlement, message, now);
            }
            UpstreamFailureKind::RateLimit => {
                let seconds = retry_after_seconds
                    .unwrap_or(RATE_LIMIT_COOLDOWN_SECONDS)
                    .clamp(1, MAX_RATE_LIMIT_COOLDOWN_SECONDS);
                self.cooldowns.insert(provider, now + (seconds as i64) * 1000);
                let message = format!("{} returned HTTP 429 rate limit", provider.label());
                let quota = self.quota.entry(provider).or_default();
                quota.last_error = Some(message.clone());
                self.last_error = Some(message);
            }
            UpstreamFailureKind::ServerError | UpstreamFailureKind::TransportError => {
                let label = if kind == UpstreamFailureKind::ServerError {
                    "upstream server error"
                } else {
                    "upstream transport error"
                };
                let message = format!("{} request failed: {label}", provider.label());
                let quota = self.quota.entry(provider).or_default();
                quota.last_error = Some(message.clone());
                self.last_error = Some(message);
            }
        }
    }

    pub fn resolve_route(
        &mut self,
        alias: &str,
        excluded: &[ProviderId],
        now: i64,
    ) -> Result<SelectedRoute, RouteError> {
        let selection = {
            let effective = self.effective_providers(now);
            let sticky = self.sticky_selection.clone();
            let ctx = PolicyContext {
                config: &self.config,
                providers: &effective,
                sticky_selection: &sticky,
                now,
            };
            policy::select_route(&ctx, alias, excluded)
        };
        match selection {
            Ok(result) => {
                let previous = self.last_routes.get(alias).map(|route| route.provider);
                self.sticky_selection
                    .insert(alias.to_string(), result.provider);
                self.last_routes.insert(
                    alias.to_string(),
                    ModelLastRoute {
                        provider: result.provider,
                        reason: result.reason,
                        is_squeeze: result.is_squeeze,
                        at: now,
                    },
                );
                self.last_decision_at = Some(now);
                if previous.is_some_and(|previous| previous != result.provider) {
                    self.last_switch_at = Some(now);
                }
                let omit_reasoning_effort = result.provider == ProviderId::CommandCode
                    && self
                        .config
                        .model(alias)
                        .is_some_and(|model| model.variants.is_none() || model.is_command_code_only());
                Ok(SelectedRoute {
                    alias: alias.to_string(),
                    provider: result.provider,
                    upstream_model_id: result.upstream_model_id,
                    reason: result.reason,
                    is_squeeze: result.is_squeeze,
                    omit_reasoning_effort,
                })
            }
            Err(error) => Err(map_selection_error(error)),
        }
    }

    pub fn sync_opencode(&mut self) -> Result<(), String> {
        if !self.config.sync_to_opencode {
            let previous = self.config.clone();
            let mut next = previous.clone();
            next.sync_to_opencode = true;
            next.validate()?;
            self.store.save_config(&next)?;
            self.config = next;
        }
        self.attempt_sync()
    }

    pub fn remove_opencode(&mut self) -> Result<(), String> {
        if self.config.sync_to_opencode {
            let previous = self.config.clone();
            let mut next = previous.clone();
            next.sync_to_opencode = false;
            next.validate()?;
            self.store.save_config(&next)?;
            self.config = next;
        }
        match sync::remove_provider_from_opencode() {
            Ok(()) => {
                self.sync_synced = false;
                self.sync_removed = true;
                self.sync_last_synced_at = Some(now_millis());
                self.sync_error = None;
                Ok(())
            }
            Err(error) => {
                self.sync_error = Some(error.clone());
                Err(error)
            }
        }
    }

    pub fn reconcile_startup_sync(&mut self) {
        if self.config.enabled && self.config.sync_to_opencode {
            let _ = self.attempt_sync();
        }
    }
}

fn map_selection_error(error: SelectionError) -> RouteError {
    match error {
        SelectionError::Disabled => RouteError::Disabled,
        SelectionError::Paused => RouteError::Paused,
        SelectionError::UnknownModel(message) => RouteError::UnknownModel(message),
        SelectionError::NoUsableProvider(message) => RouteError::NoUsableProvider(message),
        SelectionError::AllExhausted(message) => RouteError::AllExhausted(message),
        SelectionError::MissingUpstreamModel(message)
        | SelectionError::InvalidConfig(message) => RouteError::Config(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_api_rotation::types::{
        QuotaWindowSnapshot, RouteMode, RotationConfig,
    };
    use tempfile::TempDir;

    fn setup_manager(
        keys: Option<(&str, &str)>,
        enable_sync: bool,
    ) -> (TempDir, RotationManager) {
        let dir = tempfile::tempdir().unwrap();
        let store = RotationStore::new_in(dir.path());
        let mut config = RotationConfig::default();
        config.enabled = true;
        config.sync_to_opencode = enable_sync;
        store.save_config(&config).unwrap();
        if let Some((go_key, cmd_key)) = keys {
            let mut secrets = RotationSecrets::default();
            secrets.set(ProviderId::OpencodeGo, Some(go_key));
            secrets.set(ProviderId::CommandCode, Some(cmd_key));
            store.save_secrets(&secrets).unwrap();
        }
        let manager = RotationManager::new_with_store(store).unwrap();
        (dir, manager)
    }

    fn window(used_percent: f64, resets_at: Option<i64>, exhausted: bool) -> Option<QuotaWindowSnapshot> {
        Some(QuotaWindowSnapshot {
            used_percent: Some(used_percent),
            remaining_percent: Some((100.0 - used_percent).max(0.0)),
            resets_at,
            exhausted,
        })
    }

    fn valid_snapshot(used_percent: f64, resets_at: Option<i64>) -> ProviderQuotaSnapshot {
        ProviderQuotaSnapshot {
            five_hour: window(used_percent, resets_at, false),
            weekly: window(used_percent, resets_at, false),
            monthly: window(used_percent, resets_at, false),
            ..Default::default()
        }
    }

    #[test]
    fn status_serialization_never_contains_configured_keys() {
        let go_key = "oc_sk_test_secret_go_0123456789";
        let cmd_key = "cmd_test_secret_0123456789";
        let (_dir, manager) = setup_manager(Some((go_key, cmd_key)), false);
        let status = manager.status(1_000);
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains(go_key));
        assert!(!json.contains(cmd_key));
        assert_eq!(status.providers.len(), 2);
        let go = &status.providers[0];
        assert_eq!(go.id, ProviderId::OpencodeGo);
        assert!(go.key_configured);
        assert_eq!(go.key_state, KeyState::Untested);
        assert!(go.key_error.is_none());
        assert_eq!(status.summary_state, RotationSummaryState::Active);
        assert_eq!(status.provider_order.len(), 2);
        assert!(status.models.iter().any(|model| model.alias == "glm-5.3"));
    }

    #[test]
    fn apply_quota_success_sets_sticky_exhaustion_and_clears_after_reset() {
        let (_dir, mut manager) = setup_manager(None, false);
        let mut exhausted = valid_snapshot(100.0, Some(5_000));
        exhausted.weekly = window(100.0, Some(50_000), true);
        manager.apply_quota_success(ProviderId::OpencodeGo, exhausted, 1_000);
        let sticky = manager.sticky_exhausted.get(&ProviderId::OpencodeGo).unwrap();
        assert_eq!(sticky.weekly, Some(50_000));
        assert!(!manager
            .effective_providers(1_000)
            .get(&ProviderId::OpencodeGo)
            .unwrap()
            .squeeze_eligible);

        // Healthy snapshot before the sticky reset must not clear exhaustion.
        manager.apply_quota_success(
            ProviderId::OpencodeGo,
            valid_snapshot(10.0, Some(60_000)),
            2_000,
        );
        assert_eq!(
            manager.sticky_exhausted.get(&ProviderId::OpencodeGo).unwrap().weekly,
            Some(50_000)
        );
        assert!(!manager
            .effective_providers(2_000)
            .get(&ProviderId::OpencodeGo)
            .unwrap()
            .normal_eligible);

        // After reset deadline, a fresh poll clears the sticky deadline.
        manager.apply_quota_success(
            ProviderId::OpencodeGo,
            valid_snapshot(10.0, Some(60_000)),
            50_001,
        );
        assert_eq!(
            manager.sticky_exhausted.get(&ProviderId::OpencodeGo).unwrap().weekly,
            None
        );
        assert!(manager
            .effective_providers(50_001)
            .get(&ProviderId::OpencodeGo)
            .unwrap()
            .normal_eligible);
    }

    #[test]
    fn resolve_route_marks_sticky_selection_and_excludes_for_fallback() {
        let (_dir, mut manager) = setup_manager(None, false);
        manager.apply_quota_success(
            ProviderId::OpencodeGo,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );
        manager.apply_quota_success(
            ProviderId::CommandCode,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );
        let route = manager.resolve_route("glm-5.3", &[], 1_000).unwrap();
        assert_eq!(route.provider, ProviderId::OpencodeGo);
        assert_eq!(
            manager.sticky_selection.get("glm-5.3"),
            Some(&ProviderId::OpencodeGo)
        );
        assert_eq!(
            manager.last_routes.get("glm-5.3").unwrap().provider,
            ProviderId::OpencodeGo
        );
        let fallback = manager
            .resolve_route("glm-5.3", &[ProviderId::OpencodeGo], 1_001)
            .unwrap();
        assert_eq!(fallback.provider, ProviderId::CommandCode);
        assert_eq!(fallback.upstream_model_id, "zai-org/GLM-5.3");
        assert_eq!(manager.last_switch_at, Some(1_001));

        let go_only = manager
            .resolve_route("longcat-2.5-go", &[ProviderId::OpencodeGo], 1_002)
            .unwrap_err();
        assert!(matches!(go_only, RouteError::NoUsableProvider(_)));
        let unknown = manager.resolve_route("nope", &[], 1_003).unwrap_err();
        assert!(matches!(unknown, RouteError::UnknownModel(_)));
    }

    #[test]
    fn provider_lock_persists_and_forces_single_provider_without_switching() {
        let (dir, mut manager) = setup_manager(None, false);
        manager.apply_quota_success(
            ProviderId::OpencodeGo,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );
        manager.apply_quota_success(
            ProviderId::CommandCode,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );

        manager
            .set_provider_lock(Some(ProviderId::CommandCode))
            .unwrap();
        let saved = RotationStore::new_in(dir.path()).load_config().unwrap();
        assert_eq!(saved.provider_lock, Some(ProviderId::CommandCode));
        let route = manager.resolve_route("glm-5.3", &[], 1_000).unwrap();
        assert_eq!(route.provider, ProviderId::CommandCode);
        assert_eq!(route.reason, SelectionReason::OnlyProvider);
        assert!(!route.omit_reasoning_effort);
        let cmd_only = manager
            .resolve_route("glm-5.3-flashx-cmd", &[], 1_000)
            .unwrap();
        assert!(cmd_only.omit_reasoning_effort);
        let unsupported = manager
            .resolve_route("longcat-2.5-go", &[], 1_001)
            .unwrap_err();
        assert!(matches!(unsupported, RouteError::NoUsableProvider(_)));

        manager
            .set_provider_lock(Some(ProviderId::OpencodeGo))
            .unwrap();
        let go_route = manager.resolve_route("glm-5.3", &[], 1_002).unwrap();
        assert_eq!(go_route.provider, ProviderId::OpencodeGo);
        let cmd_unsupported = manager
            .resolve_route("glm-5.3-flashx-cmd", &[], 1_003)
            .unwrap_err();
        assert!(matches!(cmd_unsupported, RouteError::NoUsableProvider(_)));
        assert_eq!(
            manager.status(1_004).provider_lock,
            Some(ProviderId::OpencodeGo)
        );

        manager.set_provider_lock(None).unwrap();
        assert_eq!(manager.status(1_005).provider_lock, None);
        assert!(RotationStore::new_in(dir.path())
            .load_config()
            .unwrap()
            .provider_lock
            .is_none());
    }

    #[test]
    fn auth_failure_disables_only_provider_and_updates_error_without_secret() {
        let go_key = "oc_sk_secret_should_not_leak";
        let (_dir, mut manager) = setup_manager(Some((go_key, "cmd_key")), false);
        manager.apply_quota_success(
            ProviderId::CommandCode,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );
        manager.record_failure(ProviderId::OpencodeGo, UpstreamFailureKind::InvalidAuth, None, 1_000);
        let status = manager.status(1_000);
        let go = status
            .providers
            .iter()
            .find(|provider| provider.id == ProviderId::OpencodeGo)
            .unwrap();
        assert_eq!(go.key_state, KeyState::InvalidAuth);
        assert!(go.key_error.as_ref().unwrap().contains("invalid"));
        let route = manager.resolve_route("glm-5.3", &[], 1_001).unwrap();
        assert_eq!(route.provider, ProviderId::CommandCode);
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains(go_key));
    }

    #[test]
    fn config_mutations_validate_and_persist_without_changing_on_error() {
        let (_dir, mut manager) = setup_manager(None, false);
        assert!(manager
            .set_floor(ProviderId::OpencodeGo, QuotaWindow::Weekly, 100)
            .is_err());
        assert_eq!(manager.config().floors(ProviderId::OpencodeGo).weekly, 5);

        assert!(manager
            .set_model_mode("glm-5.2-cmd", RouteMode::Auto)
            .is_err());
        assert_eq!(
            manager.config().model("glm-5.2-cmd").unwrap().mode,
            RouteMode::CmdOnly
        );

        assert!(manager
            .set_model_volume(ProviderId::OpencodeGo, "glm-5.3", Some(-1.0))
            .is_err());
        assert_eq!(
            manager.config().model("glm-5.3").unwrap().go_monthly_usd,
            Some(200.0)
        );

        assert!(manager
            .update_model("glm-5.3", "GLM-5.3", None, None)
            .is_err());
        assert!(manager
            .update_model("glm-5.3", "  ", Some("glm-5.3".to_string()), Some("zai-org/GLM-5.3".to_string()))
            .is_err());

        manager
            .set_model_volume(ProviderId::OpencodeGo, "glm-5.3", Some(250.0))
            .unwrap();
        assert_eq!(
            manager.config().model("glm-5.3").unwrap().go_monthly_usd,
            Some(250.0)
        );
        manager
            .reset_model_volume(ProviderId::OpencodeGo, "glm-5.3")
            .unwrap();
        assert_eq!(
            manager.config().model("glm-5.3").unwrap().go_monthly_usd,
            Some(200.0)
        );

        manager
            .set_model_mode("glm-5.3", RouteMode::GoFirst)
            .unwrap();
        assert_eq!(
            manager.config().model("glm-5.3").unwrap().mode,
            RouteMode::GoFirst
        );
        manager
            .set_floor(ProviderId::OpencodeGo, QuotaWindow::Weekly, 8)
            .unwrap();
        assert_eq!(manager.config().floors(ProviderId::OpencodeGo).weekly, 8);
        manager
            .set_provider_order(vec![ProviderId::CommandCode, ProviderId::OpencodeGo])
            .unwrap();
        assert_eq!(manager.config().provider_order[0], ProviderId::CommandCode);
        assert!(manager
            .set_provider_order(vec![ProviderId::OpencodeGo])
            .is_err());

        manager
            .update_model(
                "glm-5.3",
                "GLM 5.3",
                Some("glm-5.3".to_string()),
                Some("zai-org/GLM-5.3".to_string()),
            )
            .unwrap();
        assert_eq!(
            manager.config().model("glm-5.3").unwrap().display_name,
            "GLM 5.3"
        );

        let mut hidden = 0;
        for model in manager.config().models.clone() {
            if model.visible {
                let result = manager.set_model_visible(&model.alias, false);
                if result.is_ok() {
                    hidden += 1;
                } else {
                    assert!(result.unwrap_err().contains("At least one model"));
                }
            }
        }
        assert_eq!(hidden, manager.config().models.len() - 1);
        assert_eq!(
            manager.config().models.iter().filter(|model| model.visible).count(),
            1
        );
        assert_eq!(manager.poll_delay_seconds(now_millis()), 60);
    }

    #[test]
    #[serial_test::serial]
    fn remove_opencode_clears_sync_flag_and_records_removal_result() {
        struct TestHomeGuard(Option<std::ffi::OsString>, crate::settings::AppSettings);
        impl TestHomeGuard {
            fn set(home: &std::path::Path) -> Self {
                let previous_env = std::env::var_os("CC_SWITCH_TEST_HOME");
                std::env::set_var("CC_SWITCH_TEST_HOME", home);
                let guard = Self(previous_env, crate::settings::get_settings());
                crate::settings::update_settings(Default::default()).unwrap();
                guard
            }
        }
        impl Drop for TestHomeGuard {
            fn drop(&mut self) {
                let _ = crate::settings::update_settings(self.1.clone());
                match self.0.take() {
                    Some(value) => std::env::set_var("CC_SWITCH_TEST_HOME", value),
                    None => std::env::remove_var("CC_SWITCH_TEST_HOME"),
                }
            }
        }

        let home = tempfile::tempdir().unwrap();
        let _guard = TestHomeGuard::set(home.path());
        let (_dir, mut manager) = setup_manager(None, true);
        manager.remove_opencode().unwrap();
        assert!(!manager.config().sync_to_opencode);
        assert_eq!(
            manager.store.load_config().unwrap().sync_to_opencode,
            false
        );
        let status = manager.status(now_millis());
        assert!(!status.opencode_sync.synced);
        assert!(status.opencode_sync.removed);
        assert!(status.opencode_sync.last_error.is_none());
    }

    #[test]
    fn rate_limit_failure_sets_bounded_cooldown_and_key_state_remains_valid() {
        let (_dir, mut manager) = setup_manager(None, false);
        manager.apply_quota_success(
            ProviderId::OpencodeGo,
            valid_snapshot(10.0, Some(60_000)),
            1_000,
        );
        manager.record_failure(
            ProviderId::OpencodeGo,
            UpstreamFailureKind::RateLimit,
            Some(99_999),
            1_000,
        );
        assert_eq!(manager.key_state(ProviderId::OpencodeGo), KeyState::Valid);
        assert_eq!(
            manager.cooldowns.get(&ProviderId::OpencodeGo),
            Some(&(1_000 + 3_600_000))
        );
        let effective = manager.effective_providers(1_001);
        let go = effective.get(&ProviderId::OpencodeGo).unwrap();
        assert!(!go.normal_eligible);
        assert!(!go.squeeze_eligible);
        assert_eq!(go.cooldown_until, Some(1_000 + 3_600_000));
        let later = manager.effective_providers(1_001 + 3_600_000);
        assert!(later.get(&ProviderId::OpencodeGo).unwrap().normal_eligible);
    }

    #[test]
    fn save_and_clear_key_validates_and_keeps_secret_out_of_status() {
        let (dir, mut manager) = setup_manager(None, false);
        assert!(manager.save_secret_key(ProviderId::OpencodeGo, "   ").is_err());
        assert!(manager
            .save_secret_key(ProviderId::OpencodeGo, "bad\nkey")
            .is_err());
        assert!(manager
            .save_secret_key(ProviderId::OpencodeGo, &"x".repeat(4097))
            .is_err());
        let key = "oc_sk_secret_save_test_0123456789";
        manager
            .save_secret_key(ProviderId::OpencodeGo, key)
            .unwrap();
        assert_eq!(manager.key_state(ProviderId::OpencodeGo), KeyState::Untested);
        let json = serde_json::to_string(&manager.status(1_000)).unwrap();
        assert!(!json.contains(key));
        let secrets =
            RotationStore::new_in(dir.path()).load_secrets().unwrap();
        assert_eq!(secrets.get(ProviderId::OpencodeGo), key);
        manager.clear_secret_key(ProviderId::OpencodeGo).unwrap();
        assert_eq!(manager.key_state(ProviderId::OpencodeGo), KeyState::Missing);
        let secrets =
            RotationStore::new_in(dir.path()).load_secrets().unwrap();
        assert_eq!(secrets.get(ProviderId::OpencodeGo), "");
    }
}
