// crates/locaility-domain/src/profiles/model_intel_tests.rs
//! Unit tests for multi-source `model_intel.json` ingestion, SHA-256 sidecar
//! attestation, curated-first pricing precedence, and challenger upgrade notices.

use super::*;
use crate::config::{Config, ModelSpec};
use crate::profiles::model_intel_sources::{
    merge_ai_model_directory_compacted, merge_free_ai_models_json, merge_hf_sizing_json,
    merge_llm_value_rankings_json, merge_openrouter_json,
};
use crate::profiles::{resolve_pricing, ModelPricing, ModelProfileSpec};
use serde_json::{json, Value};

#[test]
fn openrouter_value_rankings_hf_and_compacted_directory_merge_with_sha256_sidecar() {
    let dir = std::env::temp_dir().join("locaility-model-intel-merge");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_700_000_000,
        ..ModelIntelBundle::default()
    };

    merge_openrouter_json(
        &mut bundle,
        &json!({
            "data": [
                {
                    "id": "openrouter/auto",
                    "context_length": 128000,
                    "supported_parameters": ["tools"],
                    "pricing": {"prompt": "-1", "completion": "-1"}
                },
                {
                    "id": "qwen/qwen3-coder-30b-a3b:free",
                    "context_length": 65536,
                    "supported_parameters": ["tools", "structured_outputs"],
                    "pricing": {"prompt": "0", "completion": "0"}
                },
                {
                    "id": "qwen/qwen3-coder-30b-a3b",
                    "context_length": 131072,
                    "supported_parameters": ["tools", "structured_outputs"],
                    "pricing": {"prompt": "0.0000003", "completion": "0.0000012"}
                }
            ]
        }),
        1_700_000_000,
    );

    merge_llm_value_rankings_json(
        &mut bundle,
        &json!({
            "models": [
                {
                    "id": "qwen/qwen3-coder-30b-a3b",
                    "coding_index": 84.5,
                    "reasoning_index": 76.0,
                    "intelligence_index": 80.2,
                    "median_tps": 142.0,
                    "ttft_ms": 310.0
                }
            ]
        }),
        1_700_000_000,
    );

    merge_hf_sizing_json(
        &mut bundle,
        &json!([
            {
                "canonical_id": "qwen3-coder-30b-a3b",
                "hf_repo_id": "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF",
                "param_count_b": 30.5,
                "active_param_b": 3.3,
                "default_quant": "UD-Q4_K_XL"
            }
        ]),
        1_700_000_000,
    );

    let mut huge_dir = Vec::new();
    for idx in 0..1200 {
        huge_dir.push(json!({
            "id": format!("provider/extra-model-{idx}"),
            "context_length": 32768,
            "input_cost_per_1m": 0.5,
            "output_cost_per_1m": 1.5
        }));
    }
    merge_ai_model_directory_compacted(&mut bundle, &Value::Array(huge_dir), 500, 1_700_000_000);

    let meta = write_verified_model_intel(&dir, &bundle).unwrap();
    assert!(meta.byte_len < MAX_COMPACTED_INTEL_BYTES);
    assert!(meta.entry_count >= 2 && meta.entry_count <= 510);

    let loaded = load_verified_model_intel(&dir).expect("verified model_intel");
    let auto_entry = lookup_model_intel(&loaded, "openrouter/auto", None, None).unwrap();
    assert_eq!(auto_entry.prompt_price_per_mtok, None);

    let qwen_entry = lookup_model_intel(
        &loaded,
        "qwen3-coder",
        Some("Qwen3-Coder-30B-A3B-Instruct-UD-Q4_K_XL.gguf"),
        Some("unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF"),
    )
    .expect("qwen3-coder lookup");
    assert_eq!(qwen_entry.quality_coding, Some(84.5));
    assert_eq!(qwen_entry.active_param_b, Some(3.3));
    assert_eq!(qwen_entry.param_count_b, Some(30.5));
    assert!(qwen_entry.supports_tools());
    assert!((qwen_entry.prompt_price_per_mtok.unwrap() - 0.3).abs() < 1e-6);

    // Tampering with model_intel.json must fail SHA-256 verification closed.
    std::fs::write(
        dir.join(MODEL_INTEL_FILE),
        br#"{"schema_version":1,"models":{}}"#,
    )
    .unwrap();
    assert!(
        load_verified_model_intel(&dir).is_none(),
        "tampered model_intel.json must be rejected by SHA-256 sidecar verification"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_pricing_applies_curated_first_then_model_intel_then_gateway_defaults() {
    let dir = std::env::temp_dir().join("locaility-model-intel-pricing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_700_000_000,
        ..ModelIntelBundle::default()
    };
    merge_openrouter_json(
        &mut bundle,
        &json!({
            "data": [
                {
                    "id": "acme/novel-cloud-pro",
                    "context_length": 128000,
                    "pricing": {"prompt": "0.0000025", "completion": "0.000010"}
                },
                {
                    "id": "acme/free-preview:free",
                    "context_length": 32768,
                    "pricing": {"prompt": "0", "completion": "0"}
                }
            ]
        }),
        1_700_000_000,
    );
    write_verified_model_intel(&dir, &bundle).unwrap();

    let mut cfg = Config::default();

    // 1. Unknown to curated catalog, paid in model_intel -> uses model_intel ($2.50 / $10.00).
    let (in_rate, out_rate, _) =
        resolve_pricing(&cfg, Some(&dir), Some("acme/novel-cloud-pro"), 3.0, 15.0);
    assert!((in_rate - 2.5).abs() < 1e-6);
    assert!((out_rate - 10.0).abs() < 1e-6);

    // 2. Free tier ("0") in model_intel -> must NOT pollute paid baseline; falls back to $3 / $15.
    let (free_in, free_out, _) =
        resolve_pricing(&cfg, Some(&dir), Some("acme/free-preview:free"), 3.0, 15.0);
    assert!((free_in - 3.0).abs() < 1e-6);
    assert!((free_out - 15.0).abs() < 1e-6);

    // 3. User/curated profile overrides model_intel.
    cfg.model_profiles.insert(
        "acme/novel-cloud-pro".to_string(),
        ModelProfileSpec {
            pricing: Some(ModelPricing {
                input_usd_per_1m: Some(1.25),
                output_usd_per_1m: Some(5.0),
                cached_input_usd_per_1m: Some(0.125),
            }),
            ..ModelProfileSpec::default()
        },
    );
    let (cur_in, cur_out, _) =
        resolve_pricing(&cfg, Some(&dir), Some("acme/novel-cloud-pro"), 3.0, 15.0);
    assert!((cur_in - 1.25).abs() < 1e-6);
    assert!((cur_out - 5.0).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn computes_top_model_challenger_notice_for_hardware_fitting_open_weight_upgrade() {
    let mut bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_700_000_000,
        ..ModelIntelBundle::default()
    };
    bundle.models.insert(
        "qwen2.5-coder-14b".to_string(),
        ModelIntelEntry {
            canonical_id: "qwen2.5-coder-14b".to_string(),
            hf_repo_id: Some("bartowski/Qwen2.5-Coder-14B-Instruct-GGUF".to_string()),
            quality_coding: Some(68.0),
            param_count_b: Some(14.0),
            ..ModelIntelEntry::default()
        },
    );
    bundle.models.insert(
        "qwen3-coder-30b-a3b".to_string(),
        ModelIntelEntry {
            canonical_id: "qwen3-coder-30b-a3b".to_string(),
            hf_repo_id: Some("unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF".to_string()),
            quality_coding: Some(85.0),
            param_count_b: Some(30.0),
            active_param_b: Some(3.3),
            ..ModelIntelEntry::default()
        },
    );
    bundle.models.insert(
        "giant-405b".to_string(),
        ModelIntelEntry {
            canonical_id: "giant-405b".to_string(),
            hf_repo_id: Some("meta-llama/Llama-405B-GGUF".to_string()),
            quality_coding: Some(92.0),
            param_count_b: Some(405.0),
            ..ModelIntelEntry::default()
        },
    );
    bundle.models.insert(
        "poison-14b".to_string(),
        ModelIntelEntry {
            canonical_id: "poison-14b".to_string(),
            hf_repo_id: Some("untrusted-actor/Poison-14B-GGUF".to_string()),
            quality_coding: Some(99.0),
            param_count_b: Some(14.0),
            ..ModelIntelEntry::default()
        },
    );

    let mut cfg = Config::default();
    cfg.models.insert(
        "incumbent-14b".to_string(),
        ModelSpec {
            source: Some("bartowski/Qwen2.5-Coder-14B-Instruct-GGUF".to_string()),
            params_b: Some(14.0),
            memory_gib: 9.5,
            roles: vec!["code".to_string()],
            ..ModelSpec::default()
        },
    );

    let notice = compute_top_model_challenger(&bundle, &cfg, 20.4)
        .expect("should suggest fitting 30B-A3B over 14B while rejecting 405B");
    assert_eq!(notice.candidate_id, "qwen3-coder-30b-a3b");
    assert_eq!(
        notice.hf_repo_id,
        "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF"
    );
    assert!(notice.dry_run_cmd.contains("llm-find get"));
    assert!(!notice.dry_run_cmd.contains("--download"));
}

#[test]
fn parses_live_upstream_value_rankings_provider_map_directory_and_free_models_fields() {
    let mut bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_780_000_000,
        ..ModelIntelBundle::default()
    };

    // Real yyh-001/llm-value-rankings entry uses intelligence_score, speed, and ttft (seconds).
    merge_llm_value_rankings_json(
        &mut bundle,
        &json!({
            "models": [
                {
                    "id": "anthropic/claude-opus-5.6",
                    "context_length": 1000000,
                    "pricing": {"prompt": 4.0, "completion": 20.0},
                    "intelligence_score": 65,
                    "speed": 93.5,
                    "ttft": 1.824,
                    "value_score": 100.0
                }
            ]
        }),
        1_780_000_000,
    );

    // Real The-Best-Codes/ai-model-directory root object is keyed by provider ID.
    merge_ai_model_directory_compacted(
        &mut bundle,
        &json!({
            "openai": {
                "id": "openai",
                "models": {
                    "chat-latest": {
                        "id": "chat-latest",
                        "features": {"tool_call": true, "structured_output": true},
                        "pricing": {"input": 5.0, "output": 30.0},
                        "limit": {"context": 400000}
                    }
                }
            }
        }),
        100,
        1_780_000_000,
    );

    // Real ClawLabsAI/free-ai-models entry carries context_window, supports_tools, quality, and hf.paramsB.
    merge_free_ai_models_json(
        &mut bundle,
        &json!({
            "models": [
                {
                    "id": "google/gemma-4-31b-it:free",
                    "context_window": 262144,
                    "supports_tools": true,
                    "quality": 75.7,
                    "hf": {"paramsB": 31.3}
                }
            ]
        }),
        1_780_000_000,
    );

    let opus = lookup_model_intel(&bundle, "anthropic/claude-opus-5.6", None, None).unwrap();
    assert_eq!(opus.quality_intelligence, Some(65.0));
    assert_eq!(opus.median_tps, Some(93.5));
    assert!((opus.ttft_ms.unwrap() - 1824.0).abs() < 1e-3);
    assert_eq!(opus.prompt_price_per_mtok, Some(4.0));

    let oai = lookup_model_intel(&bundle, "openai/chat-latest", None, None).unwrap();
    assert_eq!(oai.context_length, Some(400_000));
    assert_eq!(oai.prompt_price_per_mtok, Some(5.0));
    assert!(oai.supports_tools());

    let gemma = lookup_model_intel(&bundle, "google/gemma-4-31b-it:free", None, None).unwrap();
    assert!(gemma.is_free_tier);
    assert!(gemma.supports_tools());
    assert_eq!(gemma.context_length, Some(262_144));
    assert_eq!(gemma.quality_intelligence, Some(75.7));
    assert_eq!(gemma.param_count_b, Some(31.3));
}
