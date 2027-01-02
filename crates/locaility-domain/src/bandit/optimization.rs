// crates/locaility-domain/src/bandit/optimization.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unified routing and inference parameter optimization profiles (`accuracy`,
//! `speed`, `cost`, `balanced`, `eco`) with per-role overrides, `X-LOCAILITY-Optimize`
//! request header parsing, and automatic UPS on-battery (`OB`) eco switching.

use axum::http::HeaderMap;
use serde::Serialize;

pub use crate::config::OptimizationProfile;
use crate::config::{Config, CostProfile};
use crate::profiles::ProfilePosture;

pub const OPTIMIZE_HEADER: &str = "X-LOCAILITY-Optimize";

pub fn parse_optimize_header(headers: &HeaderMap) -> Option<OptimizationProfile> {
    headers
        .get(OPTIMIZE_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(OptimizationProfile::parse)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EffectiveBanditPolicy {
    pub profile: OptimizationProfile,
    pub lambda_usd_per_s: f64,
    pub power_weight: f64,
    pub max_downtier_drop: f64,
    pub suppress_exploration: bool,
    pub rank_by_lcb: bool,
    pub interactive_sla_scale: f64,
    pub allow_auto_chain: bool,
    pub posture: ProfilePosture,
    pub auto_eco_triggered: bool,
}

fn normalize_role_key(role: &str) -> String {
    let lower = role.trim().to_ascii_lowercase();
    match lower.as_str() {
        "coding" | "code" => "code".to_string(),
        "triage" | "log" | "summarize" => "triage".to_string(),
        "writing" | "docs" | "prose" => "writing".to_string(),
        "reasoning" | "review" | "critique" => "reasoning".to_string(),
        _ => lower,
    }
}

/// Resolve the active `EffectiveBanditPolicy` across per-request override, UPS on-battery
/// auto-eco protection, per-role config overrides, global `router.optimization_profile`,
/// and backward-compatible `router.cost_profile` + `profile_posture` fallback.
pub fn resolve_optimization_policy(
    cfg: &Config,
    role_hint: Option<&str>,
    request_override: Option<OptimizationProfile>,
    ups_on_battery: bool,
) -> EffectiveBanditPolicy {
    let mut auto_eco_triggered = false;
    let mut explicit = request_override;

    if explicit.is_none() && ups_on_battery && cfg.router.auto_eco_on_battery {
        explicit = Some(OptimizationProfile::Eco);
        auto_eco_triggered = true;
    }

    if explicit.is_none() {
        if let Some(hint) = role_hint.map(str::trim).filter(|s| !s.is_empty()) {
            let norm = normalize_role_key(hint);
            if let Some(p) = cfg.router.role_profiles.get(&norm) {
                explicit = Some(*p);
            } else if let Some(p) = cfg.router.role_profiles.get(&hint.to_ascii_lowercase()) {
                explicit = Some(*p);
            }
        }
    }

    let mut posture_override: Option<ProfilePosture> = None;
    let profile = match explicit {
        Some(p) => p,
        None => match cfg.router.optimization_profile {
            Some(p) => p,
            None => {
                if let Some(raw) = cfg.profile_posture.as_deref() {
                    posture_override = ProfilePosture::parse(raw);
                }
                match cfg.router.cost_profile {
                    CostProfile::Cheapest => OptimizationProfile::Cost,
                    CostProfile::Balanced => OptimizationProfile::Balanced,
                    CostProfile::Fastest => OptimizationProfile::Speed,
                }
            }
        },
    };

    let drop = cfg.router.max_downtier_quality_drop.clamp(0.0, 0.25);
    let (lambda, power, drop_cap, suppress, lcb, sla, chain, default_posture) = match profile {
        OptimizationProfile::Accuracy => (
            0.00040,
            0.75,
            0.0,
            true,
            true,
            1.35,
            true,
            ProfilePosture::Quality,
        ),
        OptimizationProfile::Speed => (
            0.00350,
            0.50,
            drop,
            false,
            false,
            0.65,
            false,
            ProfilePosture::Fast,
        ),
        OptimizationProfile::Cost => (
            0.00015,
            1.25,
            drop.max(0.03),
            false,
            false,
            1.25,
            false,
            ProfilePosture::Eco,
        ),
        OptimizationProfile::Balanced => (
            0.00080,
            1.00,
            drop,
            false,
            false,
            1.00,
            false,
            ProfilePosture::Balanced,
        ),
        OptimizationProfile::Eco => (
            0.00030,
            2.50,
            drop.max(0.03),
            false,
            false,
            1.35,
            false,
            ProfilePosture::Eco,
        ),
    };

    EffectiveBanditPolicy {
        profile,
        lambda_usd_per_s: lambda,
        power_weight: power,
        max_downtier_drop: drop_cap,
        suppress_exploration: suppress,
        rank_by_lcb: lcb,
        interactive_sla_scale: sla,
        allow_auto_chain: chain,
        posture: posture_override.unwrap_or(default_posture),
        auto_eco_triggered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn header_parses_all_profiles_and_aliases() {
        let mut h = HeaderMap::new();
        for (v, p) in [
            ("accuracy", OptimizationProfile::Accuracy),
            ("prioritize_accuracy", OptimizationProfile::Accuracy),
            ("speed", OptimizationProfile::Speed),
            ("prioritize_speed", OptimizationProfile::Speed),
            ("cost", OptimizationProfile::Cost),
            ("prioritize_cost", OptimizationProfile::Cost),
            ("balanced", OptimizationProfile::Balanced),
            ("eco", OptimizationProfile::Eco),
        ] {
            h.insert("x-locaility-optimize", HeaderValue::from_static(v));
            assert_eq!(parse_optimize_header(&h), Some(p));
        }
        h.insert("x-locaility-optimize", HeaderValue::from_static("invalid"));
        assert_eq!(parse_optimize_header(&h), None);
    }

    #[test]
    fn profile_table_and_ups_battery_auto_eco_work() {
        let mut c = Config::default();
        let acc = resolve_optimization_policy(&c, None, Some(OptimizationProfile::Accuracy), false);
        assert_eq!(acc.max_downtier_drop, 0.0);
        assert!(acc.suppress_exploration && acc.rank_by_lcb && acc.allow_auto_chain);
        assert_eq!(acc.posture, ProfilePosture::Quality);

        let spd = resolve_optimization_policy(&c, None, Some(OptimizationProfile::Speed), false);
        assert!((spd.lambda_usd_per_s - 0.00350).abs() < 1e-9);
        assert_eq!(spd.posture, ProfilePosture::Fast);

        let bat = resolve_optimization_policy(&c, None, None, true);
        assert_eq!(bat.profile, OptimizationProfile::Eco);
        assert!(bat.auto_eco_triggered);
        assert!((bat.power_weight - 2.50).abs() < 1e-9);

        c.router
            .role_profiles
            .insert("code".into(), OptimizationProfile::Accuracy);
        let role_pol = resolve_optimization_policy(&c, Some("coding"), None, false);
        assert_eq!(role_pol.profile, OptimizationProfile::Accuracy);
    }

    #[test]
    fn legacy_cost_profile_and_posture_fallback_preserved() {
        let mut c = Config::default();
        c.router.cost_profile = CostProfile::Fastest;
        c.profile_posture = Some("quality".into());
        let p = resolve_optimization_policy(&c, None, None, false);
        assert_eq!(p.profile, OptimizationProfile::Speed);
        assert_eq!(p.posture, ProfilePosture::Quality);
    }
}
