// crates/locaility-domain/src/profiles/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for per-model parameter profiles: catalog matching, five-layer
//! resolution, fill_missing / clamp (probe safety) / enforce policies, header
//! directives, pricing resolution, and calibration helpers.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, HeaderValue};
use serde_json::json;

use super::apply::{apply_to_chat_body, parse_directives};
use super::calibrate::recommended_max_rounds_for_speed;
use super::catalog::{Catalog, MatchKind};
use super::resolve::{resolve_profile, ResolveInput};
use super::{
    ModelPricing, ModelProfileSpec, ParamBounds, ParamValues, ProfilePolicy, ProfilePosture,
};

fn sample_catalog() -> Catalog {
    Catalog::from_json_str(
        r#"{
          "schema_version": 1,
          "profiles": {
            "qwen4*": {
              "family": "qwen3.5-moe",
              "kind": "local",
              "thinking_model": true,
              "policy": "fill_missing",
              "defaults": { "max_tokens": 8192, "temperature": 0.2, "max_rounds": 4 },
              "bounds": { "max_tokens_min": 8192, "max_tokens_floor_above": 256 },
              "by_task": {
                "triage": { "max_tokens": 2048, "temperature": 0.1 },
                "hard": { "max_tokens": 12288 }
              },
              "by_posture": {
                "eco": { "max_tokens": 6144, "max_rounds": 3 },
                "quality": { "max_tokens": 16384, "max_rounds": 5 }
              }
            },
            "gemini-3.8-flash*": {
              "family": "gemini-3.8",
              "kind": "cloud",
              "provider": "google",
              "thinking_model": true,
              "defaults": { "max_tokens": 8192, "reasoning_effort": "low" },
              "by_posture": {
                "eco": { "reasoning_effort": "minimal", "max_tokens": 4096 },
                "quality": { "reasoning_effort": "medium", "max_tokens": 16384 }
              },
              "pricing": { "input_usd_per_1m": 0.825, "output_usd_per_1m": 4.125 }
            },
            "gemini-3.*": {
              "family": "gemini-3",
              "kind": "cloud",
              "defaults": { "max_tokens": 4096 }
            },
            "*": {
              "defaults": { "temperature": 0.3 }
            }
          }
        }"#,
    )
}

#[test]
fn catalog_lookup_prefers_exact_over_api_over_longest_glob_over_wildcard() {
    let mut map = BTreeMap::new();
    map.insert(
        "*".to_string(),
        ModelProfileSpec {
            defaults: ParamValues {
                max_tokens: Some(1024),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    map.insert(
        "gemini-3.*".to_string(),
        ModelProfileSpec {
            defaults: ParamValues {
                max_tokens: Some(4096),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    map.insert(
        "gemini-3.8-flash*".to_string(),
        ModelProfileSpec {
            defaults: ParamValues {
                max_tokens: Some(8192),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    map.insert(
        "exact-local".to_string(),
        ModelProfileSpec {
            defaults: ParamValues {
                max_tokens: Some(16384),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let cat = Catalog::from_map(map);

    let (pat, _, kind) = cat.lookup("exact-local", None, None).unwrap();
    assert_eq!(pat, "exact-local");
    assert_eq!(kind, MatchKind::Exact);

    let (pat, _, kind) = cat.lookup("alias", Some("exact-local"), None).unwrap();
    assert_eq!(pat, "exact-local");
    assert_eq!(kind, MatchKind::ApiModel);

    let (pat, _, kind) = cat.lookup("gemini-3.8-flash-exp", None, None).unwrap();
    assert_eq!(pat, "gemini-3.8-flash*");
    assert_eq!(kind, MatchKind::Glob);

    let (pat, _, kind) = cat.lookup("unknown-model", None, None).unwrap();
    assert_eq!(pat, "*");
    assert_eq!(kind, MatchKind::Wildcard);
}

#[test]
fn five_layer_resolution_and_posture_precedence() {
    let cat = sample_catalog();
    let mut user_profiles = BTreeMap::new();
    user_profiles.insert(
        "qwen4*".to_string(),
        ModelProfileSpec {
            defaults: ParamValues {
                temperature: Some(0.15),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let inline = ModelProfileSpec {
        policy: Some(ProfilePolicy::Clamp),
        defaults: ParamValues {
            max_rounds: Some(3),
            ..Default::default()
        },
        ..Default::default()
    };

    let resolved = resolve_profile(
        &cat,
        ResolveInput {
            model: "qwen4",
            api_model: None,
            source: None,
            task: Some("hard"),
            posture: ProfilePosture::Eco,
            policy_override: None,
            user_profiles: &user_profiles,
            model_inline: Some(&inline),
        },
    );
    // by_task.hard (12288) wins over eco posture (6144) and catalog base (8192).
    assert_eq!(resolved.params.max_tokens, Some(12288));
    // user config.model_profiles temperature (0.15) wins over catalog (0.2).
    assert_eq!(resolved.params.temperature, Some(0.15));
    // inline models.qwen4.profile sets clamp policy and max_rounds=3.
    assert_eq!(resolved.policy, ProfilePolicy::Clamp);
    assert_eq!(resolved.params.max_rounds, Some(3));
    assert!(resolved.sources.contains_key("max_tokens"));
}

#[test]
fn clamp_protects_tiny_probes_but_raises_4k_thinking_defaults() {
    let cat = sample_catalog();
    let mut resolved = resolve_profile(
        &cat,
        ResolveInput {
            model: "qwen4",
            api_model: None,
            source: None,
            task: None,
            posture: ProfilePosture::Balanced,
            policy_override: Some(ProfilePolicy::Clamp),
            user_profiles: &BTreeMap::new(),
            model_inline: None,
        },
    );
    resolved.bounds = ParamBounds {
        max_tokens_min: Some(8192),
        max_tokens_floor_above: Some(256),
        temperature_max: Some(0.5),
        ..Default::default()
    };

    // Tiny probe (max_tokens = 64 <= 256) stays untouched!
    let mut probe = json!({"model": "qwen4", "max_tokens": 64, "temperature": 0.0});
    let rep_probe = apply_to_chat_body(&mut probe, &resolved);
    assert_eq!(probe["max_tokens"], json!(64));
    assert_eq!(probe["temperature"], json!(0.0));
    assert!(!rep_probe.applied.contains(&"max_tokens".to_string()));

    // Harness default (max_tokens = 4096 > 256 and < 8192) is bumped to 8192!
    let mut harness = json!({"model": "qwen4", "max_tokens": 4096, "temperature": 0.9});
    let rep_harness = apply_to_chat_body(&mut harness, &resolved);
    assert_eq!(harness["max_tokens"], json!(8192));
    assert_eq!(harness["temperature"], json!(0.5));
    assert!(rep_harness.applied.contains(&"max_tokens".to_string()));
    assert!(rep_harness.applied.contains(&"temperature".to_string()));
    assert!(rep_harness
        .header_value
        .as_deref()
        .is_some_and(|h| h.contains("qwen4*") && h.contains("clamp")));
}

#[test]
fn fill_missing_and_enforce_behave_as_specified() {
    let cat = sample_catalog();
    let fill = resolve_profile(
        &cat,
        ResolveInput {
            model: "gemini-3.8-flash",
            api_model: None,
            source: None,
            task: None,
            posture: ProfilePosture::Balanced,
            policy_override: Some(ProfilePolicy::FillMissing),
            user_profiles: &BTreeMap::new(),
            model_inline: None,
        },
    );
    let mut body = json!({"model": "gemini-3.8-flash", "max_tokens": 2048});
    let rep = apply_to_chat_body(&mut body, &fill);
    assert_eq!(body["max_tokens"], json!(2048));
    assert_eq!(body["reasoning_effort"], json!("low"));
    assert_eq!(rep.applied, vec!["reasoning_effort".to_string()]);

    let mut enforced = fill.clone();
    enforced.policy = ProfilePolicy::Enforce;
    let mut body2 =
        json!({"model": "gemini-3.8-flash", "max_tokens": 2048, "reasoning_effort": "high"});
    let rep2 = apply_to_chat_body(&mut body2, &enforced);
    assert_eq!(body2["max_tokens"], json!(8192));
    assert_eq!(body2["reasoning_effort"], json!("low"));
    assert!(rep2.applied.contains(&"max_tokens".to_string()));
    assert!(rep2.applied.contains(&"reasoning_effort".to_string()));
}

#[test]
fn header_directives_parse_bypass_posture_policy_and_task() {
    let mut off = HeaderMap::new();
    off.insert("x-locaility-profile", HeaderValue::from_static("off"));
    assert!(parse_directives(&off).bypass);

    let mut combo = HeaderMap::new();
    combo.insert("x-locaility-profile", HeaderValue::from_static("eco:clamp"));
    combo.insert("x-locaility-task-kind", HeaderValue::from_static("hard"));
    let d = parse_directives(&combo);
    assert!(!d.bypass);
    assert_eq!(d.posture, Some(ProfilePosture::Eco));
    assert_eq!(d.policy, Some(ProfilePolicy::Clamp));
    assert_eq!(d.task.as_deref(), Some("hard"));
}

#[test]
fn pricing_fallback_and_speed_calibration_rules() {
    let p = ModelPricing {
        input_usd_per_1m: Some(0.02),
        output_usd_per_1m: Some(0.10),
        cached_input_usd_per_1m: None,
    };
    let (i, o, c) = p.resolved_rates(3.0, 15.0);
    assert!((i - 0.02).abs() < 1e-9);
    assert!((o - 0.10).abs() < 1e-9);
    assert!((c - 0.002).abs() < 1e-9);

    assert_eq!(recommended_max_rounds_for_speed(44.0, true), 2);
    assert_eq!(recommended_max_rounds_for_speed(85.0, true), 3);
    assert_eq!(recommended_max_rounds_for_speed(150.0, true), 4);
    assert_eq!(recommended_max_rounds_for_speed(150.0, false), 5);
}

#[test]
fn embedded_catalog_parses_with_expected_benchmark_families() {
    let cat = Catalog::load(None);
    assert!(cat.lookup("qwen4", None, None).is_some());
    assert!(cat.lookup("qwen3-coder", None, None).is_some());
    assert!(cat.lookup("gemini-3.8-flash", None, None).is_some());
    assert!(cat.lookup("gemini-3.1-pro-preview", None, None).is_some());
    assert!(cat
        .lookup("deepseek/deepseek-v4.1-flash-1214", None, None)
        .is_some());
}
