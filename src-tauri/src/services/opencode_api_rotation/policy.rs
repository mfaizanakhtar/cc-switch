use std::collections::HashMap;

use super::types::{
    ModelRouteConfig, ProviderId, ProviderQuotaSnapshot, QuotaWindow, RotationConfig, RouteMode,
    SelectionReason, StickyExhaustion, WindowFloors,
};

const EPSILON: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveProvider {
    pub id: ProviderId,
    pub key_usable: bool,
    pub normal_eligible: bool,
    pub squeeze_eligible: bool,
    pub normal_headroom: Option<f64>,
    pub squeeze_headroom: Option<f64>,
    pub exhausted_until: Option<i64>,
    pub cooldown_until: Option<i64>,
    pub has_known_windows: bool,
    pub has_unknown_windows: bool,
}

pub fn evaluate_provider(
    id: ProviderId,
    key_usable: bool,
    floors: WindowFloors,
    quota: &ProviderQuotaSnapshot,
    sticky: &StickyExhaustion,
    cooldown_until: Option<i64>,
    now: i64,
) -> EffectiveProvider {
    let cooldown_active = cooldown_until.is_some_and(|until| now < until);
    let mut normal_ok = true;
    let mut squeeze_ok = true;
    let mut any_exhausted = false;
    let mut known_count = 0usize;
    let mut unknown_count = 0usize;
    let mut normal_min = f64::INFINITY;
    let mut squeeze_min = f64::INFINITY;
    let mut blocking_resets = Vec::new();

    for window in [
        QuotaWindow::FiveHour,
        QuotaWindow::Weekly,
        QuotaWindow::Monthly,
    ] {
        let snapshot = quota.window(window);
        let floor = f64::from(floors.get(window));
        let sticky_until = sticky.get(window);
        let sticky_active = sticky_until.is_some_and(|until| now < until);
        let remaining = snapshot
            .and_then(|value| value.remaining_percent)
            .filter(|value| value.is_finite());
        let snapshot_exhausted = snapshot.is_some_and(|value| {
            value.exhausted
                || value
                    .remaining_percent
                    .is_some_and(|remaining| remaining <= 0.0)
        });

        if sticky_active || snapshot_exhausted {
            any_exhausted = true;
            normal_ok = false;
            squeeze_ok = false;
            if let Some(reset) = snapshot
                .and_then(|value| value.resets_at)
                .or(sticky_until)
            {
                blocking_resets.push(reset);
            }
            if remaining.is_some() {
                known_count += 1;
            } else {
                unknown_count += 1;
            }
            continue;
        }

        match remaining {
            Some(remaining) => {
                known_count += 1;
                if remaining > 0.0 {
                    normal_min = normal_min.min(remaining - floor);
                    squeeze_min = squeeze_min.min(remaining);
                    if remaining <= floor {
                        normal_ok = false;
                    }
                } else {
                    any_exhausted = true;
                    normal_ok = false;
                    squeeze_ok = false;
                }
            }
            None => unknown_count += 1,
        }
    }

    let available = key_usable && !cooldown_active;
    let normal_eligible = available && !any_exhausted && normal_ok;
    let squeeze_eligible = available && !any_exhausted && squeeze_ok;
    let normal_headroom = if normal_eligible && known_count > 0 && normal_min.is_finite() {
        Some(normal_min)
    } else {
        None
    };
    let squeeze_headroom = if squeeze_eligible && known_count > 0 && squeeze_min.is_finite() {
        Some(squeeze_min)
    } else {
        None
    };
    let exhausted_until = if any_exhausted {
        blocking_resets
            .into_iter()
            .filter(|reset| *reset > now)
            .min()
    } else {
        None
    };

    EffectiveProvider {
        id,
        key_usable,
        normal_eligible,
        squeeze_eligible,
        normal_headroom,
        squeeze_headroom,
        exhausted_until,
        cooldown_until: if cooldown_active {
            cooldown_until
        } else {
            None
        },
        has_known_windows: known_count > 0,
        has_unknown_windows: unknown_count > 0,
    }
}

fn valid_volume(value: Option<f64>) -> Option<f64> {
    value.filter(|volume| volume.is_finite() && *volume >= 0.0)
}

pub fn auto_preferred_provider(model: &ModelRouteConfig) -> Option<ProviderId> {
    let go_available = model.go_model_id().is_some();
    let cmd_available = model.cmd_model_id().is_some();
    if go_available && !cmd_available {
        return Some(ProviderId::OpencodeGo);
    }
    if cmd_available && !go_available {
        return Some(ProviderId::CommandCode);
    }
    if !go_available || !cmd_available {
        return None;
    }
    let go_volume = valid_volume(model.go_monthly_usd);
    let cmd_volume = valid_volume(model.cmd_monthly_usd);
    match (go_volume, cmd_volume) {
        (Some(go), Some(cmd)) if (go - cmd).abs() <= EPSILON => None,
        (Some(go), Some(cmd)) => Some(if go > cmd {
            ProviderId::OpencodeGo
        } else {
            ProviderId::CommandCode
        }),
        (Some(_), None) => Some(ProviderId::OpencodeGo),
        (None, Some(_)) => Some(ProviderId::CommandCode),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionResult {
    pub provider: ProviderId,
    pub upstream_model_id: String,
    pub reason: SelectionReason,
    pub is_squeeze: bool,
    pub preferred_provider: Option<ProviderId>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectionError {
    Disabled,
    Paused,
    UnknownModel(String),
    NoUsableProvider(String),
    AllExhausted(String),
    MissingUpstreamModel(String),
    InvalidConfig(String),
}

pub struct PolicyContext<'a> {
    pub config: &'a RotationConfig,
    pub providers: &'a HashMap<ProviderId, EffectiveProvider>,
    pub sticky_selection: &'a HashMap<String, ProviderId>,
    pub now: i64,
}

fn provider_rank(config: &RotationConfig, provider: ProviderId) -> usize {
    config.provider_rank(provider)
}

fn allowed_providers(model: &ModelRouteConfig, mode: RouteMode) -> Vec<ProviderId> {
    let has_go = model.go_model_id().is_some();
    let has_cmd = model.cmd_model_id().is_some();
    match mode {
        RouteMode::GoOnly => {
            if has_go {
                vec![ProviderId::OpencodeGo]
            } else {
                Vec::new()
            }
        }
        RouteMode::CmdOnly => {
            if has_cmd {
                vec![ProviderId::CommandCode]
            } else {
                Vec::new()
            }
        }
        RouteMode::Auto | RouteMode::GoFirst | RouteMode::CmdFirst => {
            let mut providers = Vec::new();
            if has_go {
                providers.push(ProviderId::OpencodeGo);
            }
            if has_cmd {
                providers.push(ProviderId::CommandCode);
            }
            providers
        }
    }
}

fn effective<'a>(
    ctx: &'a PolicyContext<'_>,
    provider: ProviderId,
) -> Option<&'a EffectiveProvider> {
    ctx.providers.get(&provider)
}

fn preferred_for_model(model: &ModelRouteConfig, mode: RouteMode) -> Option<ProviderId> {
    if mode.is_only() || model.route_only_provider().is_some() {
        return model.route_only_provider().or_else(|| mode.preferred_provider());
    }
    mode.preferred_provider()
        .or_else(|| auto_preferred_provider(model))
}

fn upstream_model_id(
    alias: &str,
    model: &ModelRouteConfig,
    provider: ProviderId,
) -> Result<String, SelectionError> {
    let id = match provider {
        ProviderId::OpencodeGo => model.go_model_id(),
        ProviderId::CommandCode => model.cmd_model_id(),
    };
    id.map(str::to_string).ok_or_else(|| {
        SelectionError::MissingUpstreamModel(format!(
            "Model '{alias}' has no upstream model ID for {}",
            provider.label()
        ))
    })
}

fn choose_by_provider_order(
    candidates: &[ProviderId],
    config: &RotationConfig,
) -> Option<ProviderId> {
    candidates
        .iter()
        .copied()
        .min_by_key(|provider| provider_rank(config, *provider))
}

fn tie_preference_for_squeeze(
    model: &ModelRouteConfig,
    candidates: &[ProviderId],
    config: &RotationConfig,
) -> Option<ProviderId> {
    if let Some(preferred) = model.mode.preferred_provider() {
        if candidates.contains(&preferred) {
            return Some(preferred);
        }
    }
    if model.mode == RouteMode::Auto {
        if let Some(preferred) = auto_preferred_provider(model) {
            if candidates.contains(&preferred) {
                return Some(preferred);
            }
        }
    }
    choose_by_provider_order(candidates, config)
}

fn provider_details(allowed: &[ProviderId], ctx: &PolicyContext<'_>) -> String {
    allowed
        .iter()
        .map(|provider| {
            let Some(state) = effective(ctx, *provider) else {
                return format!("{}: unavailable", provider.label());
            };
            if !state.key_usable {
                format!("{}: key unavailable", provider.label())
            } else if let Some(until) = state.cooldown_until {
                format!("{}: cooldown until {until}", provider.label())
            } else if let Some(until) = state.exhausted_until {
                format!("{}: exhausted until {until}", provider.label())
            } else if state.normal_eligible {
                format!("{}: normal", provider.label())
            } else if state.squeeze_eligible {
                format!("{}: below floor (squeeze)", provider.label())
            } else if state.has_unknown_windows && !state.has_known_windows {
                format!("{}: quota unknown", provider.label())
            } else {
                format!("{}: exhausted", provider.label())
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn select_route(
    ctx: &PolicyContext<'_>,
    alias: &str,
    excluded: &[ProviderId],
) -> Result<SelectionResult, SelectionError> {
    if !ctx.config.enabled {
        return Err(SelectionError::Disabled);
    }
    if ctx.config.paused {
        return Err(SelectionError::Paused);
    }
    let Some(model) = ctx.config.model(alias) else {
        return Err(SelectionError::UnknownModel(format!(
            "Model '{alias}' is not in the OpenCode API rotation catalog"
        )));
    };
    if model.go_model_id().is_none() && model.cmd_model_id().is_none() {
        return Err(SelectionError::InvalidConfig(format!(
            "Model '{alias}' has no configured provider model ID"
        )));
    }
    let mode = model.mode;
    let provider_lock = ctx.config.provider_lock;
    let mut allowed = allowed_providers(model, mode);
    if let Some(locked) = provider_lock {
        allowed.retain(|provider| *provider == locked);
    }
    allowed.retain(|provider| !excluded.contains(provider));
    if allowed.is_empty() {
        let message = match provider_lock {
            Some(locked) if !model.supports_provider(locked) => format!(
                "Model '{alias}' is unavailable while provider lock is set to {}.",
                locked.label()
            ),
            _ => format!("No usable provider is available for model '{alias}'."),
        };
        return Err(SelectionError::NoUsableProvider(message));
    }

    let normal: Vec<ProviderId> = allowed
        .iter()
        .copied()
        .filter(|provider| {
            effective(ctx, *provider).is_some_and(|state| state.normal_eligible)
        })
        .collect();
    let squeeze: Vec<ProviderId> = allowed
        .iter()
        .copied()
        .filter(|provider| {
            effective(ctx, *provider).is_some_and(|state| state.squeeze_eligible)
        })
        .collect();

    if normal.is_empty() {
        if squeeze.is_empty() {
            let details = provider_details(&allowed, ctx);
            let has_usable_key = allowed.iter().any(|provider| {
                effective(ctx, *provider).is_some_and(|state| state.key_usable)
            });
            let has_cooldown = allowed.iter().any(|provider| {
                effective(ctx, *provider)
                    .and_then(|state| state.cooldown_until)
                    .is_some()
            });
            let message = if has_usable_key || has_cooldown {
                format!("All allowed providers are exhausted for model '{alias}' ({details}).")
            } else {
                format!("No usable provider key is configured for model '{alias}' ({details}).")
            };
            return Err(if has_usable_key || has_cooldown {
                SelectionError::AllExhausted(message)
            } else {
                SelectionError::NoUsableProvider(message)
            });
        }

        let max_score = squeeze
            .iter()
            .filter_map(|provider| {
                effective(ctx, *provider).and_then(|state| state.squeeze_headroom)
            })
            .fold(f64::NEG_INFINITY, f64::max);
        let tied: Vec<ProviderId> = squeeze
            .iter()
            .copied()
            .filter(|provider| {
                if !max_score.is_finite() {
                    return true;
                }
                let score = effective(ctx, *provider)
                    .and_then(|state| state.squeeze_headroom)
                    .unwrap_or(f64::NEG_INFINITY);
                (score - max_score).abs() <= EPSILON
            })
            .collect();
        let chosen = tie_preference_for_squeeze(model, &tied, ctx.config)
            .or_else(|| choose_by_provider_order(&tied, ctx.config))
            .ok_or_else(|| {
                SelectionError::NoUsableProvider(format!(
                    "No usable provider is available for model '{alias}'."
                ))
            })?;
        let upstream = upstream_model_id(alias, model, chosen)?;
        return Ok(SelectionResult {
            provider: chosen,
            upstream_model_id: upstream,
            reason: SelectionReason::Squeeze,
            is_squeeze: true,
            preferred_provider: preferred_for_model(model, mode),
        });
    }

    if normal.len() == 1 {
        let chosen = normal[0];
        let only_provider =
            ctx.config.provider_lock.is_some() || model.route_only_provider().is_some() || mode.is_only();
        let preferred = preferred_for_model(model, mode);
        let (reason, preferred_provider) = if ctx.config.provider_lock.is_some() {
            (SelectionReason::OnlyProvider, Some(chosen))
        } else if only_provider {
            (SelectionReason::OnlyProvider, preferred)
        } else if let Some(preferred_provider) = preferred {
            if chosen == preferred_provider {
                (
                    if mode == RouteMode::Auto {
                        SelectionReason::AutoVolume
                    } else {
                        SelectionReason::FirstChoice
                    },
                    Some(preferred_provider),
                )
            } else {
                (SelectionReason::Fallback, Some(preferred_provider))
            }
        } else {
            (SelectionReason::TieHeadroom, None)
        };
        let upstream = upstream_model_id(alias, model, chosen)?;
        return Ok(SelectionResult {
            provider: chosen,
            upstream_model_id: upstream,
            reason,
            is_squeeze: false,
            preferred_provider,
        });
    }

    let chosen_and_reason = match mode {
        RouteMode::GoFirst | RouteMode::CmdFirst | RouteMode::GoOnly | RouteMode::CmdOnly => {
            let preferred = mode.preferred_provider();
            if let Some(preferred) = preferred {
                if normal.contains(&preferred) {
                    (preferred, SelectionReason::FirstChoice)
                } else {
                    let fallback = choose_by_provider_order(&normal, ctx.config).ok_or_else(
                        || {
                            SelectionError::NoUsableProvider(format!(
                                "No usable provider is available for model '{alias}'."
                            ))
                        },
                    )?;
                    (fallback, SelectionReason::Fallback)
                }
            } else {
                let chosen = choose_by_provider_order(&normal, ctx.config).ok_or_else(|| {
                    SelectionError::NoUsableProvider(format!(
                        "No usable provider is available for model '{alias}'."
                    ))
                })?;
                (chosen, SelectionReason::OnlyProvider)
            }
        }
        RouteMode::Auto => {
            let preferred = if model.route_only_provider().is_some() {
                model.route_only_provider()
            } else {
                auto_preferred_provider(model)
            };
            let volumes_tied = match (
                valid_volume(model.go_monthly_usd),
                valid_volume(model.cmd_monthly_usd),
            ) {
                (Some(go), Some(cmd)) => (go - cmd).abs() <= EPSILON,
                (None, None) => true,
                _ => false,
            };
            if !volumes_tied {
                if let Some(preferred) = preferred {
                    if normal.contains(&preferred) {
                        (preferred, SelectionReason::AutoVolume)
                    } else {
                        let fallback =
                            choose_by_provider_order(&normal, ctx.config).ok_or_else(|| {
                                SelectionError::NoUsableProvider(format!(
                                    "No usable provider is available for model '{alias}'."
                                ))
                            })?;
                        (fallback, SelectionReason::Fallback)
                    }
                } else {
                    let chosen = choose_by_provider_order(&normal, ctx.config).ok_or_else(|| {
                        SelectionError::NoUsableProvider(format!(
                            "No usable provider is available for model '{alias}'."
                        ))
                    })?;
                    (chosen, SelectionReason::AutoVolume)
                }
            } else if let Some(sticky) = ctx
                .sticky_selection
                .get(alias)
                .copied()
                .filter(|provider| normal.contains(provider))
            {
                (sticky, SelectionReason::TieHeadroom)
            } else {
                let any_known = normal
                    .iter()
                    .any(|provider| effective(ctx, *provider).is_some_and(|state| state.normal_headroom.is_some()));
                if !any_known {
                    let chosen = choose_by_provider_order(&normal, ctx.config).ok_or_else(|| {
                        SelectionError::NoUsableProvider(format!(
                            "No usable provider is available for model '{alias}'."
                        ))
                    })?;
                    (chosen, SelectionReason::TiePriority)
                } else {
                    let max_headroom = normal
                        .iter()
                        .filter_map(|provider| {
                            effective(ctx, *provider).and_then(|state| state.normal_headroom)
                        })
                        .fold(f64::NEG_INFINITY, f64::max);
                    let best: Vec<ProviderId> = normal
                        .iter()
                        .copied()
                        .filter(|provider| {
                            let score = effective(ctx, *provider)
                                .and_then(|state| state.normal_headroom)
                                .unwrap_or(f64::NEG_INFINITY);
                            (score - max_headroom).abs() <= EPSILON
                        })
                        .collect();
                    if best.len() == 1 {
                        (best[0], SelectionReason::TieHeadroom)
                    } else {
                        let chosen = choose_by_provider_order(&best, ctx.config).ok_or_else(|| {
                            SelectionError::NoUsableProvider(format!(
                                "No usable provider is available for model '{alias}'."
                            ))
                        })?;
                        (chosen, SelectionReason::TiePriority)
                    }
                }
            }
        }
    };

    let (provider, reason) = chosen_and_reason;
    let upstream = upstream_model_id(alias, model, provider)?;
    let preferred_provider = preferred_for_model(model, mode);
    Ok(SelectionResult {
        provider,
        upstream_model_id: upstream,
        reason,
        is_squeeze: false,
        preferred_provider,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_api_rotation::types::{
        QuotaWindowSnapshot, RotationConfig, StickyExhaustion, WindowFloors,
    };

    fn window(used_percent: f64, resets_at: Option<i64>, exhausted: bool) -> Option<QuotaWindowSnapshot> {
        Some(QuotaWindowSnapshot {
            used_percent: Some(used_percent),
            remaining_percent: Some((100.0 - used_percent).max(0.0)),
            resets_at,
            exhausted,
        })
    }

    fn config_with_model(alias: &str, mode: RouteMode, go_volume: Option<f64>, cmd_volume: Option<f64>) -> RotationConfig {
        let mut config = RotationConfig::default();
        config.enabled = true;
        let model = config.model_mut(alias).unwrap();
        model.mode = mode;
        model.go_monthly_usd = go_volume;
        model.cmd_monthly_usd = cmd_volume;
        config
    }

    #[allow(clippy::too_many_arguments)]
    fn effective_for(
        id: ProviderId,
        normal_eligible: bool,
        squeeze_eligible: bool,
        normal_headroom: Option<f64>,
        squeeze_headroom: Option<f64>,
        key_usable: bool,
        exhausted_until: Option<i64>,
        cooldown_until: Option<i64>,
    ) -> EffectiveProvider {
        EffectiveProvider {
            id,
            key_usable,
            normal_eligible,
            squeeze_eligible,
            normal_headroom,
            squeeze_headroom,
            exhausted_until,
            cooldown_until,
            has_known_windows: true,
            has_unknown_windows: false,
        }
    }

    fn select_with<'a>(
        config: &'a RotationConfig,
        go: EffectiveProvider,
        cmd: EffectiveProvider,
        sticky: &'a HashMap<String, ProviderId>,
        alias: &str,
        excluded: &[ProviderId],
    ) -> Result<SelectionResult, SelectionError> {
        let mut providers = HashMap::new();
        providers.insert(ProviderId::OpencodeGo, go);
        providers.insert(ProviderId::CommandCode, cmd);
        let ctx = PolicyContext {
            config,
            providers: &providers,
            sticky_selection: sticky,
            now: 1_000,
        };
        select_route(&ctx, alias, excluded)
    }

    fn no_sticky() -> HashMap<String, ProviderId> {
        HashMap::new()
    }

    fn normal_go() -> EffectiveProvider {
        effective_for(ProviderId::OpencodeGo, true, true, Some(50.0), Some(55.0), true, None, None)
    }

    fn normal_cmd() -> EffectiveProvider {
        effective_for(ProviderId::CommandCode, true, true, Some(40.0), Some(45.0), true, None, None)
    }

    #[test]
    fn auto_prefers_higher_published_volume() {
        let config = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::AutoVolume);
        assert_eq!(result.upstream_model_id, "glm-5.3");

        let config = config_with_model("glm-5.3-flash", RouteMode::Auto, Some(60.0), Some(100.0));
        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3-flash", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.upstream_model_id, "z-ai/glm-5.3-flash");
    }

    #[test]
    fn equal_volume_uses_sticky_current_then_headroom_then_provider_order() {
        let config = config_with_model("deepseek-v4.1-flash", RouteMode::Auto, Some(100.0), Some(100.0));
        let mut sticky = HashMap::new();
        sticky.insert("deepseek-v4.1-flash".to_string(), ProviderId::CommandCode);
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "deepseek-v4.1-flash", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.reason, SelectionReason::TieHeadroom);

        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "deepseek-v4.1-flash", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::TieHeadroom);

        let equal_go = effective_for(ProviderId::OpencodeGo, true, true, Some(40.0), Some(45.0), true, None, None);
        let equal_cmd = effective_for(ProviderId::CommandCode, true, true, Some(40.0), Some(45.0), true, None, None);
        let result = select_with(&config, equal_go, equal_cmd, &sticky, "deepseek-v4.1-flash", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::TiePriority);

        let mut reversed = config.clone();
        reversed.provider_order = vec![ProviderId::CommandCode, ProviderId::OpencodeGo];
        let equal_go = effective_for(ProviderId::OpencodeGo, true, true, Some(40.0), Some(45.0), true, None, None);
        let equal_cmd = effective_for(ProviderId::CommandCode, true, true, Some(40.0), Some(45.0), true, None, None);
        let result = select_with(&reversed, equal_go, equal_cmd, &sticky, "deepseek-v4.1-flash", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
    }

    #[test]
    fn provider_lock_forces_single_provider_and_blocks_unsupported_models() {
        let mut config = config_with_model("glm-5.3", RouteMode::Auto, Some(60.0), Some(200.0));
        config.provider_lock = Some(ProviderId::OpencodeGo);
        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::OnlyProvider);
        assert_eq!(result.preferred_provider, Some(ProviderId::OpencodeGo));

        // Excluding the locked provider must not fall back to the other provider.
        let error = select_with(
            &config,
            normal_go(),
            normal_cmd(),
            &sticky,
            "glm-5.3",
            &[ProviderId::OpencodeGo],
        )
        .unwrap_err();
        assert!(matches!(error, SelectionError::NoUsableProvider(_)));

        // Command Code-only models are unavailable under an OpenCode Go lock.
        let mut cmd_config =
            config_with_model("glm-5.2-cmd", RouteMode::CmdOnly, None, Some(20.0));
        cmd_config.provider_lock = Some(ProviderId::OpencodeGo);
        let error = select_with(
            &cmd_config,
            normal_go(),
            normal_cmd(),
            &sticky,
            "glm-5.2-cmd",
            &[],
        )
        .unwrap_err();
        let SelectionError::NoUsableProvider(message) = error else {
            panic!("expected NoUsableProvider");
        };
        assert!(message.contains("provider lock"));
        assert!(message.contains("OpenCode Go"));

        let mut cmd_lock = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        cmd_lock.provider_lock = Some(ProviderId::CommandCode);
        let result = select_with(
            &cmd_lock,
            normal_go(),
            normal_cmd(),
            &sticky,
            "glm-5.3",
            &[],
        )
        .unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.reason, SelectionReason::OnlyProvider);
    }

    #[test]
    fn go_first_and_cmd_first_fallback_when_preferred_not_normal() {
        let config = config_with_model("glm-5.3", RouteMode::GoFirst, Some(200.0), Some(60.0));
        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::FirstChoice);

        let below_floor_go = effective_for(ProviderId::OpencodeGo, false, true, None, Some(4.0), true, None, None);
        let result = select_with(&config, below_floor_go, normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.reason, SelectionReason::Fallback);
        assert_eq!(result.preferred_provider, Some(ProviderId::OpencodeGo));

        let config = config_with_model("glm-5.3", RouteMode::CmdFirst, Some(200.0), Some(60.0));
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.reason, SelectionReason::FirstChoice);
    }

    #[test]
    fn go_only_and_cmd_only_never_fallback() {
        let config = config_with_model("glm-5.2-cmd", RouteMode::CmdOnly, None, Some(70.0));
        let sticky = no_sticky();
        let go_only_fail = effective_for(ProviderId::OpencodeGo, false, false, None, None, true, None, None);
        let result = select_with(&config, go_only_fail, normal_cmd(), &sticky, "glm-5.2-cmd", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert_eq!(result.reason, SelectionReason::OnlyProvider);

        let cmd_unavailable = effective_for(ProviderId::CommandCode, false, false, None, None, false, None, None);
        let go_ok = normal_go();
        let err = select_with(&config, go_ok, cmd_unavailable.clone(), &sticky, "glm-5.2-cmd", &[]).unwrap_err();
        assert!(matches!(err, SelectionError::NoUsableProvider(_)));
        let err = select_with(&config, normal_go(), cmd_unavailable, &sticky, "glm-5.2-cmd", &[ProviderId::CommandCode]).unwrap_err();
        assert!(matches!(err, SelectionError::NoUsableProvider(_)));

        let config_go = config_with_model("longcat-2.5-go", RouteMode::GoOnly, Some(60.0), None);
        let go_unavailable = effective_for(ProviderId::OpencodeGo, false, false, None, None, false, None, None);
        let err = select_with(&config_go, go_unavailable, normal_cmd(), &sticky, "longcat-2.5-go", &[]).unwrap_err();
        assert!(matches!(err, SelectionError::NoUsableProvider(_)));
    }

    #[test]
    fn below_floor_provider_is_skipped_when_other_is_normal() {
        let config = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        let sticky = no_sticky();
        let go_below = effective_for(ProviderId::OpencodeGo, false, true, None, Some(4.0), true, None, None);
        let result = select_with(&config, go_below, normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert!(!result.is_squeeze);
        assert_eq!(result.reason, SelectionReason::Fallback);
    }

    #[test]
    fn both_below_floor_enters_squeeze_and_picks_most_headroom() {
        let config = config_with_model("glm-5.3", RouteMode::GoFirst, Some(200.0), Some(60.0));
        let sticky = no_sticky();
        let go_low = effective_for(ProviderId::OpencodeGo, false, true, None, Some(4.0), true, None, None);
        let cmd_low = effective_for(ProviderId::CommandCode, false, true, None, Some(3.0), true, None, None);
        let result = select_with(&config, go_low, cmd_low, &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert!(result.is_squeeze);
        assert_eq!(result.reason, SelectionReason::Squeeze);

        let cmd_more = effective_for(ProviderId::CommandCode, false, true, None, Some(4.0), true, None, None);
        let go_less = effective_for(ProviderId::OpencodeGo, false, true, None, Some(3.0), true, None, None);
        let result = select_with(&config, go_less, cmd_more, &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        assert!(result.is_squeeze);

        let go_eq = effective_for(ProviderId::OpencodeGo, false, true, None, Some(3.0), true, None, None);
        let cmd_eq = effective_for(ProviderId::CommandCode, false, true, None, Some(3.0), true, None, None);
        let result = select_with(&config, go_eq, cmd_eq, &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
    }

    #[test]
    fn single_provider_row_uses_squeeze_when_below_floor() {
        let config = config_with_model("longcat-2.5-go", RouteMode::GoOnly, Some(60.0), None);
        let sticky = no_sticky();
        let go_below = effective_for(ProviderId::OpencodeGo, false, true, None, Some(2.0), true, None, None);
        let result = select_with(&config, go_below, normal_cmd(), &sticky, "longcat-2.5-go", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert!(result.is_squeeze);
        assert_eq!(result.reason, SelectionReason::Squeeze);
    }

    #[test]
    fn truly_exhausted_or_cooldown_provider_is_not_squeezed() {
        let config = config_with_model("glm-5.3", RouteMode::GoFirst, Some(200.0), Some(60.0));
        let sticky = no_sticky();
        let go_exhausted = effective_for(ProviderId::OpencodeGo, false, false, None, None, true, Some(5_000), None);
        let cmd_cooldown = effective_for(ProviderId::CommandCode, false, false, None, None, true, None, Some(5_000));
        let err = select_with(&config, go_exhausted.clone(), cmd_cooldown, &sticky, "glm-5.3", &[]).unwrap_err();
        let SelectionError::AllExhausted(message) = &err else {
            panic!("expected exhausted error, got {err:?}");
        };
        assert!(message.contains("OpenCode Go"));
        assert!(message.contains("Command Code"));

        let go_below = effective_for(ProviderId::OpencodeGo, false, true, None, Some(3.0), true, None, None);
        let cmd_exhausted = effective_for(ProviderId::CommandCode, false, false, None, None, true, Some(5_000), None);
        let result = select_with(&config, go_below, cmd_exhausted, &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert!(result.is_squeeze);
    }

    #[test]
    fn unknown_windows_do_not_block_and_missing_volume_falls_back() {
        let floors = WindowFloors::default();
        let empty_quota = ProviderQuotaSnapshot::default();
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &empty_quota,
            &StickyExhaustion::default(),
            None,
            1_000,
        );
        assert!(effective.normal_eligible);
        assert!(effective.normal_headroom.is_none());
        assert!(effective.has_unknown_windows);
        assert!(!effective.has_known_windows);

        let config = config_with_model("glm-5.3", RouteMode::Auto, None, Some(60.0));
        let sticky = no_sticky();
        let result = select_with(&config, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::CommandCode);
        let config_both_missing = config_with_model("glm-5.3", RouteMode::Auto, None, None);
        let equal_go = effective_for(ProviderId::OpencodeGo, true, true, None, None, true, None, None);
        let equal_cmd = effective_for(ProviderId::CommandCode, true, true, None, None, true, None, None);
        let result = select_with(&config_both_missing, equal_go, equal_cmd, &sticky, "glm-5.3", &[]).unwrap();
        assert_eq!(result.provider, ProviderId::OpencodeGo);
        assert_eq!(result.reason, SelectionReason::TiePriority);
    }

    #[test]
    fn disabled_paused_unknown_alias_and_missing_upstream_model_errors() {
        let sticky = no_sticky();
        let mut disabled = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        disabled.enabled = false;
        assert_eq!(
            select_with(&disabled, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap_err(),
            SelectionError::Disabled
        );
        let mut paused = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        paused.paused = true;
        assert_eq!(
            select_with(&paused, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap_err(),
            SelectionError::Paused
        );
        let active = config_with_model("glm-5.3", RouteMode::Auto, Some(200.0), Some(60.0));
        assert!(matches!(
            select_with(&active, normal_go(), normal_cmd(), &sticky, "nope", &[]).unwrap_err(),
            SelectionError::UnknownModel(_)
        ));

        let mut missing = active.clone();
        missing.model_mut("glm-5.3").unwrap().go_model_id = None;
        missing.model_mut("glm-5.3").unwrap().cmd_model_id = None;
        let err = select_with(&missing, normal_go(), normal_cmd(), &sticky, "glm-5.3", &[]).unwrap_err();
        assert_eq!(
            err,
            SelectionError::InvalidConfig(
                "Model 'glm-5.3' has no configured provider model ID".to_string()
            )
        );
    }

    #[test]
    fn evaluate_provider_floors_sticky_exhaustion_cooldown_and_headroom() {
        let floors = WindowFloors::default();
        let mut quota = ProviderQuotaSnapshot {
            five_hour: window(40.0, Some(2_000), false),
            weekly: window(60.0, Some(5_000), false),
            monthly: window(30.0, Some(9_000), false),
            ..Default::default()
        };
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &quota,
            &StickyExhaustion::default(),
            None,
            1_000,
        );
        assert!(effective.normal_eligible);
        assert_eq!(effective.normal_headroom, Some(35.0)); // 40-5 is weakest
        assert_eq!(effective.squeeze_headroom, Some(40.0));

        // Below floor on weekly: not normal, still squeeze eligible.
        quota.weekly = window(96.0, Some(5_000), false);
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &quota,
            &StickyExhaustion::default(),
            None,
            1_000,
        );
        assert!(!effective.normal_eligible);
        assert!(effective.squeeze_eligible);
        assert_eq!(effective.squeeze_headroom, Some(4.0));

        // Sticky exhaustion blocks even if snapshot looks healthy.
        let mut sticky = StickyExhaustion::default();
        sticky.set(QuotaWindow::Weekly, Some(5_000));
        let mut exhausted_quota = quota.clone();
        exhausted_quota.weekly = window(0.0, Some(5_000), true);
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &exhausted_quota,
            &sticky,
            None,
            1_000,
        );
        assert!(!effective.normal_eligible);
        assert!(!effective.squeeze_eligible);
        assert_eq!(effective.exhausted_until, Some(5_000));

        // After reset deadline with healthy snapshot, sticky deadline no longer blocks.
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &quota,
            &sticky,
            None,
            5_001,
        );
        assert!(!effective.normal_eligible);
        assert!(effective.squeeze_eligible);

        // Active cooldown blocks both normal and squeeze.
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            true,
            floors,
            &quota,
            &StickyExhaustion::default(),
            Some(2_000),
            1_000,
        );
        assert!(!effective.normal_eligible);
        assert!(!effective.squeeze_eligible);
        assert_eq!(effective.cooldown_until, Some(2_000));

        // Missing key blocks everything.
        let effective = evaluate_provider(
            ProviderId::OpencodeGo,
            false,
            floors,
            &quota,
            &StickyExhaustion::default(),
            None,
            1_000,
        );
        assert!(!effective.normal_eligible);
        assert!(!effective.squeeze_eligible);
    }
}
