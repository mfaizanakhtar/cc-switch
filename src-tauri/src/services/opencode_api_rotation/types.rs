use serde::{Deserialize, Serialize};
use std::fmt;

pub const DEFAULT_FLOOR_PERCENT: u8 = 5;
pub const DEFAULT_POLL_SECONDS: u64 = 60;
pub const MAX_POLL_SECONDS: u64 = 3600;
pub const MIN_POLL_SECONDS: u64 = 5;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    OpencodeGo,
    CommandCode,
}

impl ProviderId {
    pub const ALL: [ProviderId; 2] = [ProviderId::OpencodeGo, ProviderId::CommandCode];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpencodeGo => "opencode-go",
            Self::CommandCode => "command-code",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpencodeGo => "OpenCode Go",
            Self::CommandCode => "Command Code",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "opencode-go" => Ok(Self::OpencodeGo),
            "command-code" => Ok(Self::CommandCode),
            other => Err(format!(
                "Unknown provider '{other}'. Expected 'opencode-go' or 'command-code'."
            )),
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum RouteMode {
    Auto,
    GoFirst,
    CmdFirst,
    GoOnly,
    CmdOnly,
}

impl RouteMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::GoFirst => "go-first",
            Self::CmdFirst => "cmd-first",
            Self::GoOnly => "go-only",
            Self::CmdOnly => "cmd-only",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "go-first" => Ok(Self::GoFirst),
            "cmd-first" => Ok(Self::CmdFirst),
            "go-only" => Ok(Self::GoOnly),
            "cmd-only" => Ok(Self::CmdOnly),
            other => Err(format!(
                "Unknown model mode '{other}'. Expected auto, go-first, cmd-first, go-only, or cmd-only."
            )),
        }
    }

    pub fn is_only(self) -> bool {
        matches!(self, Self::GoOnly | Self::CmdOnly)
    }

    pub fn preferred_provider(self) -> Option<ProviderId> {
        match self {
            Self::GoFirst | Self::GoOnly => Some(ProviderId::OpencodeGo),
            Self::CmdFirst | Self::CmdOnly => Some(ProviderId::CommandCode),
            Self::Auto => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaWindow {
    FiveHour,
    Weekly,
    Monthly,
}

impl QuotaWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FiveHour => "five-hour",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "five-hour" | "five_hour" | "fivehour" | "5h" => Ok(Self::FiveHour),
            "weekly" | "week" => Ok(Self::Weekly),
            "monthly" | "month" => Ok(Self::Monthly),
            other => Err(format!(
                "Unknown quota window '{other}'. Expected five-hour, weekly, or monthly."
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowFloors {
    pub five_hour: u8,
    pub weekly: u8,
    pub monthly: u8,
}

impl Default for WindowFloors {
    fn default() -> Self {
        Self {
            five_hour: DEFAULT_FLOOR_PERCENT,
            weekly: DEFAULT_FLOOR_PERCENT,
            monthly: DEFAULT_FLOOR_PERCENT,
        }
    }
}

impl WindowFloors {
    pub fn validate(&self) -> Result<(), String> {
        for (window, value) in [
            (QuotaWindow::FiveHour, self.five_hour),
            (QuotaWindow::Weekly, self.weekly),
            (QuotaWindow::Monthly, self.monthly),
        ] {
            if value > 99 {
                return Err(format!(
                    "Floor for {} must be between 0 and 99 (got {value})",
                    window.as_str()
                ));
            }
        }
        Ok(())
    }

    pub fn get(&self, window: QuotaWindow) -> u8 {
        match window {
            QuotaWindow::FiveHour => self.five_hour,
            QuotaWindow::Weekly => self.weekly,
            QuotaWindow::Monthly => self.monthly,
        }
    }

    pub fn set(&mut self, window: QuotaWindow, value: u8) -> Result<(), String> {
        if value > 99 {
            return Err(format!(
                "Floor for {} must be between 0 and 99 (got {value})",
                window.as_str()
            ));
        }
        match window {
            QuotaWindow::FiveHour => self.five_hour = value,
            QuotaWindow::Weekly => self.weekly = value,
            QuotaWindow::Monthly => self.monthly = value,
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderSettings {
    pub floors: WindowFloors,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderSettingsMap {
    pub opencode_go: ProviderSettings,
    pub command_code: ProviderSettings,
}

impl ProviderSettingsMap {
    pub fn get(&self, id: ProviderId) -> &ProviderSettings {
        match id {
            ProviderId::OpencodeGo => &self.opencode_go,
            ProviderId::CommandCode => &self.command_code,
        }
    }

    pub fn get_mut(&mut self, id: ProviderId) -> &mut ProviderSettings {
        match id {
            ProviderId::OpencodeGo => &mut self.opencode_go,
            ProviderId::CommandCode => &mut self.command_code,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.opencode_go.floors.validate()?;
        self.command_code.floors.validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteConfig {
    pub alias: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_monthly_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd_monthly_usd: Option<f64>,
    /// Context window (tokens) sent to OpenCode as the model limit. Shared
    /// aliases use the smaller of the provider values so auto-routing stays safe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    /// Reasoning effort variants to expose in OpenCode. When omitted, OpenCode
    /// derives its generic default variants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variants: Option<Vec<String>>,
    #[serde(default)]
    pub mode: RouteMode,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub builtin: bool,
}

impl Default for RouteMode {
    fn default() -> Self {
        Self::Auto
    }
}

fn default_true() -> bool {
    true
}

impl ModelRouteConfig {
    pub fn go_model_id(&self) -> Option<&str> {
        self.go_model_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    pub fn cmd_model_id(&self) -> Option<&str> {
        self.cmd_model_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    pub fn route_only_provider(&self) -> Option<ProviderId> {
        match (self.go_model_id().is_some(), self.cmd_model_id().is_some()) {
            (true, false) => Some(ProviderId::OpencodeGo),
            (false, true) => Some(ProviderId::CommandCode),
            _ => None,
        }
    }

    pub fn supports_provider(&self, provider: ProviderId) -> bool {
        match provider {
            ProviderId::OpencodeGo => self.go_model_id().is_some(),
            ProviderId::CommandCode => self.cmd_model_id().is_some(),
        }
    }

    pub fn is_command_code_only(&self) -> bool {
        self.cmd_model_id().is_some() && self.go_model_id().is_none()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.alias.trim().is_empty() {
            return Err("Model alias cannot be empty".to_string());
        }
        if self.display_name.trim().is_empty() {
            return Err(format!(
                "Model '{}' must have a display name",
                self.alias
            ));
        }
        let go = self.go_model_id().is_some();
        let cmd = self.cmd_model_id().is_some();
        if !go && !cmd {
            return Err(format!(
                "Model '{}' must map to at least one provider model ID",
                self.alias
            ));
        }
        if go && !cmd && self.mode != RouteMode::GoOnly {
            return Err(format!(
                "OpenCode Go-only model '{}' must use mode 'go-only'",
                self.alias
            ));
        }
        if cmd && !go && self.mode != RouteMode::CmdOnly {
            return Err(format!(
                "Command Code-only model '{}' must use mode 'cmd-only'",
                self.alias
            ));
        }
        if let Some(context_limit) = self.context_limit {
            if context_limit == 0 {
                return Err(format!(
                    "Model '{}' context limit must be greater than zero",
                    self.alias
                ));
            }
        }
        if let Some(variants) = &self.variants {
            if variants.is_empty() {
                return Err(format!(
                    "Model '{}' variants must not be empty",
                    self.alias
                ));
            }
            let mut seen = std::collections::HashSet::new();
            for variant in variants {
                let name = variant.trim();
                if name.is_empty() {
                    return Err(format!(
                        "Model '{}' has an empty variant name",
                        self.alias
                    ));
                }
                if !seen.insert(name.to_string()) {
                    return Err(format!(
                        "Model '{}' lists variant '{name}' more than once",
                        self.alias
                    ));
                }
            }
        }
        for (name, value) in [
            ("OpenCode Go", self.go_monthly_usd),
            ("Command Code", self.cmd_monthly_usd),
        ] {
            if let Some(value) = value {
                if !value.is_finite() || value < 0.0 {
                    return Err(format!(
                        "Published monthly volume for {name} on '{}' must be a finite non-negative number",
                        self.alias
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RotationConfig {
    pub version: u32,
    pub enabled: bool,
    pub paused: bool,
    pub sync_to_opencode: bool,
    pub poll_seconds: u64,
    pub provider_order: Vec<ProviderId>,
    pub provider_lock: Option<ProviderId>,
    pub providers: ProviderSettingsMap,
    pub models: Vec<ModelRouteConfig>,
}

impl Default for RotationConfig {
    fn default() -> Self {
        Self {
            version: 1,
            enabled: false,
            paused: false,
            sync_to_opencode: true,
            poll_seconds: DEFAULT_POLL_SECONDS,
            provider_order: vec![ProviderId::OpencodeGo, ProviderId::CommandCode],
            provider_lock: None,
            providers: ProviderSettingsMap::default(),
            models: crate::services::opencode_api_rotation::store::builtin_models(),
        }
    }
}

impl RotationConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 {
            return Err("Rotation config version must be at least 1".to_string());
        }
        if !(MIN_POLL_SECONDS..=MAX_POLL_SECONDS).contains(&self.poll_seconds) {
            return Err(format!(
                "Poll seconds must be between {MIN_POLL_SECONDS} and {MAX_POLL_SECONDS}"
            ));
        }
        if self.provider_order.len() != 2
            || !self.provider_order.contains(&ProviderId::OpencodeGo)
            || !self.provider_order.contains(&ProviderId::CommandCode)
        {
            return Err(
                "Provider order must contain opencode-go and command-code exactly once"
                    .to_string(),
            );
        }
        self.providers.validate()?;
        if self.models.is_empty() {
            return Err("Rotation model catalog cannot be empty".to_string());
        }
        let mut aliases = std::collections::HashSet::new();
        for model in &self.models {
            model.validate()?;
            if !aliases.insert(model.alias.clone()) {
                return Err(format!("Duplicate model alias '{}'", model.alias));
            }
        }
        if !self.models.iter().any(|model| model.visible) {
            return Err("At least one model must remain visible for OpenCode sync".to_string());
        }
        if let Some(provider) = self.provider_lock {
            if !self
                .models
                .iter()
                .any(|model| model.visible && model.supports_provider(provider))
            {
                return Err(format!(
                    "At least one visible model must support {} while provider lock is active",
                    provider.label()
                ));
            }
        }
        Ok(())
    }

    pub fn model(&self, alias: &str) -> Option<&ModelRouteConfig> {
        self.models.iter().find(|model| model.alias == alias)
    }

    pub fn model_mut(&mut self, alias: &str) -> Option<&mut ModelRouteConfig> {
        self.models.iter_mut().find(|model| model.alias == alias)
    }

    pub fn provider_rank(&self, provider: ProviderId) -> usize {
        self.provider_order
            .iter()
            .position(|candidate| *candidate == provider)
            .unwrap_or(usize::MAX)
    }

    pub fn floors(&self, provider: ProviderId) -> WindowFloors {
        self.providers.get(provider).floors
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RotationSecrets {
    pub opencode_go_key: String,
    pub command_code_key: String,
}

impl RotationSecrets {
    pub fn get(&self, provider: ProviderId) -> &str {
        match provider {
            ProviderId::OpencodeGo => &self.opencode_go_key,
            ProviderId::CommandCode => &self.command_code_key,
        }
    }

    pub fn set(&mut self, provider: ProviderId, key: Option<&str>) {
        match provider {
            ProviderId::OpencodeGo => {
                self.opencode_go_key = key.unwrap_or_default().trim().to_string()
            }
            ProviderId::CommandCode => {
                self.command_code_key = key.unwrap_or_default().trim().to_string()
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindowSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    #[serde(default)]
    pub exhausted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderQuotaSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<QuotaWindowSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<QuotaWindowSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly: Option<QuotaWindowSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<i64>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl ProviderQuotaSnapshot {
    pub fn window(&self, window: QuotaWindow) -> Option<&QuotaWindowSnapshot> {
        match window {
            QuotaWindow::FiveHour => self.five_hour.as_ref(),
            QuotaWindow::Weekly => self.weekly.as_ref(),
            QuotaWindow::Monthly => self.monthly.as_ref(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StickyExhaustion {
    pub five_hour: Option<i64>,
    pub weekly: Option<i64>,
    pub monthly: Option<i64>,
}

impl StickyExhaustion {
    pub fn get(&self, window: QuotaWindow) -> Option<i64> {
        match window {
            QuotaWindow::FiveHour => self.five_hour,
            QuotaWindow::Weekly => self.weekly,
            QuotaWindow::Monthly => self.monthly,
        }
    }

    pub fn set(&mut self, window: QuotaWindow, until: Option<i64>) {
        match window {
            QuotaWindow::FiveHour => self.five_hour = until,
            QuotaWindow::Weekly => self.weekly = until,
            QuotaWindow::Monthly => self.monthly = until,
        }
    }

    pub fn clear_all(&mut self) {
        self.five_hour = None;
        self.weekly = None;
        self.monthly = None;
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
    Missing,
    Untested,
    Valid,
    InvalidAuth,
    NoEntitlement,
    Error,
}

impl KeyState {
    pub fn usable(self) -> bool {
        matches!(self, Self::Valid | Self::Untested)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Normal,
    Squeeze,
    Exhausted,
    Cooldown,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SelectionReason {
    AutoVolume,
    TieHeadroom,
    TiePriority,
    FirstChoice,
    Fallback,
    OnlyProvider,
    Squeeze,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelLastRoute {
    pub provider: ProviderId,
    pub reason: SelectionReason,
    pub is_squeeze: bool,
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeSyncInfo {
    pub synced: bool,
    pub removed: bool,
    pub path: String,
    pub proxy_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatus {
    pub id: ProviderId,
    pub label: String,
    pub key_configured: bool,
    pub key_state: KeyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_error: Option<String>,
    pub floors: WindowFloors,
    pub quota: ProviderQuotaSnapshot,
    pub normal_eligible: bool,
    pub squeeze_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_headroom: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squeeze_headroom: Option<f64>,
    pub state: ProviderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhausted_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    pub priority: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub alias: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_monthly_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd_monthly_usd: Option<f64>,
    pub mode: RouteMode,
    pub visible: bool,
    pub builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_only: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_preferred_provider: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_route: Option<ModelLastRoute>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RotationSummaryState {
    Disabled,
    Paused,
    Active,
    Squeeze,
    Exhausted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RotationStatus {
    pub enabled: bool,
    pub paused: bool,
    pub proxy_running: bool,
    pub poll_seconds: u64,
    pub provider_order: Vec<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_lock: Option<ProviderId>,
    pub providers: Vec<ProviderStatus>,
    pub models: Vec<ModelStatus>,
    pub opencode_sync: OpenCodeSyncInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_decision_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_switch_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub summary_state: RotationSummaryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_reset: Option<i64>,
}
