// crates/locaility-core/src/licensing/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[test]
fn quantized_gguf_cannot_launder_base_llama_or_non_commercial_license() {
    // Review Focus #1: A third-party GGUF wrapper tags itself MIT or omits license,
    // while base_model tag or repo lineage / profile family is Llama 3.3 or CC-BY-NC-4.0.
    let res_llama = intersect_model_licenses(
        "bartowski/Llama-3.3-70B-Instruct-GGUF",
        None,
        Some("mit"),
        &[
            "license:mit".to_string(),
            "base_model:meta-llama/Llama-3.3-70B-Instruct".to_string(),
        ],
        false,
    );
    assert_eq!(res_llama.license_id, "llama3.3");
    assert_eq!(
        res_llama.commercial_use,
        CommercialUsePosture::ThresholdOrConditions
    );
    assert_eq!(
        res_llama.required_ui_badge.as_deref(),
        Some("Built with Llama")
    );
    assert!(res_llama.requires_explicit_consent);

    let nc_profile = ModelLicensing {
        license_id: "cc-by-nc-4.0".to_string(),
        commercial_use: CommercialUsePosture::NonCommercial,
        redistribution: RedistributionPosture::Restricted,
        attribution_required: true,
    };
    let res_nc = intersect_model_licenses(
        "community/command-r-gguf",
        Some(&nc_profile),
        Some("apache-2.0"),
        &[],
        false,
    );
    assert_eq!(res_nc.license_id, "cc-by-nc-4.0");
    assert_eq!(res_nc.commercial_use, CommercialUsePosture::NonCommercial);
    assert_eq!(res_nc.redistribution, RedistributionPosture::Restricted);
    assert!(res_nc.requires_explicit_consent);
}

#[test]
fn permissive_apache_and_mit_are_zero_friction_while_restricted_gates_cleanly() {
    // Review Focus #2: Permissive models pass without consent prompts, while restricted
    // models fail non-blockingly in headless mode until --accept-license is passed once.
    let dir = std::env::temp_dir().join(format!("locaility-lic-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let apache_prof = ModelLicensing {
        license_id: "apache-2.0".to_string(),
        commercial_use: CommercialUsePosture::Allowed,
        redistribution: RedistributionPosture::WithNotice,
        attribution_required: true,
    };
    let apache = intersect_model_licenses(
        "Qwen/Qwen3-Coder-30B-A3B-GGUF",
        Some(&apache_prof),
        Some("apache-2.0"),
        &[],
        false,
    );
    assert!(!apache.requires_explicit_consent);
    assert!(ensure_model_consent(
        &dir,
        "Qwen/Qwen3-Coder-30B-A3B-GGUF",
        "code",
        &apache,
        false,
        ConsentMethod::CliFlag,
        false,
    )
    .is_ok());

    let llama = intersect_model_licenses(
        "meta-llama/Llama-3.3-70B-Instruct",
        None,
        Some("llama3.3"),
        &[],
        true,
    );
    assert!(llama.requires_explicit_consent);
    let err = ensure_model_consent(
        &dir,
        "meta-llama/Llama-3.3-70B-Instruct",
        "code",
        &llama,
        false,
        ConsentMethod::CliFlag,
        false,
    )
    .unwrap_err();
    assert_eq!(err.code, "license_consent_required");
    assert!(err.cli_hint.contains("--accept-license"));

    // Accept once via flag; subsequent calls without the flag succeed from persisted state.
    ensure_model_consent(
        &dir,
        "meta-llama/Llama-3.3-70B-Instruct",
        "code",
        &llama,
        true,
        ConsentMethod::CliFlag,
        false,
    )
    .unwrap();
    ensure_model_consent(
        &dir,
        "meta-llama/Llama-3.3-70B-Instruct",
        "code",
        &llama,
        false,
        ConsentMethod::CliFlag,
        false,
    )
    .unwrap();

    // LAN staging gates restricted models on same_entity_cluster and blocks prohibited models.
    let nc = intersect_model_licenses(
        "CohereForAI/aya-23-8B",
        None,
        Some("cc-by-nc-4.0"),
        &[],
        false,
    );
    let stage_err =
        ensure_lan_staging_consent(&dir, "aya-8b", &nc, false, ConsentMethod::ApiConfirmation)
            .unwrap_err();
    assert_eq!(stage_err.code, "cluster_attestation_required");
    ensure_lan_staging_consent(&dir, "aya-8b", &nc, true, ConsentMethod::ApiConfirmation).unwrap();
    ensure_lan_staging_consent(&dir, "aya-8b", &nc, false, ConsentMethod::ApiConfirmation).unwrap();

    let mut prohib = nc.clone();
    prohib.redistribution = RedistributionPosture::Prohibited;
    let p_err = ensure_lan_staging_consent(
        &dir,
        "prohib-m",
        &prohib,
        true,
        ConsentMethod::ApiConfirmation,
    )
    .unwrap_err();
    assert_eq!(p_err.code, "redistribution_prohibited");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sidecar_write_read_and_header_base64_roundtrip() {
    let dir = std::env::temp_dir().join(format!("locaility-sidecar-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let weight = dir.join("Llama-3.3-70B.Q4_K_M.gguf");
    std::fs::write(&weight, b"GGUF").unwrap();
    let lic = intersect_model_licenses(
        "bartowski/Llama-3.3-70B-Instruct-GGUF",
        None,
        Some("llama3.3"),
        &[],
        false,
    );
    let sc = WeightLicenseSidecar::new(
        "llama3-70b",
        Some("bartowski/Llama-3.3-70B-Instruct-GGUF".to_string()),
        Some("deadbeef".to_string()),
        Some("0123456789abcdef".repeat(4)),
        lic,
    );
    let sc_path = write_weight_sidecar(&weight, &sc).unwrap();
    assert!(sc_path.is_file());
    let loaded = read_weight_sidecar(&weight).expect("sidecar should load");
    assert_eq!(loaded, sc);

    let b64 = encode_sidecar_header_b64(&sc).unwrap();
    let decoded = decode_sidecar_header_b64(&b64).unwrap();
    assert_eq!(decoded, sc);
    assert!(decode_sidecar_header_b64("not-valid-b64!").is_err());

    let mut forged = serde_json::to_value(&sc).unwrap();
    forged["license"]["license_id"] = serde_json::json!("forged-unknown-lic");
    let forged_b64 =
        crate::licensing::sidecar::encode_raw_b64_for_test(&serde_json::to_vec(&forged).unwrap());
    assert!(
        decode_sidecar_header_b64(&forged_b64).is_err(),
        "sidecar decoder must reject unknown license_id"
    );

    let mut forged_url = serde_json::to_value(&sc).unwrap();
    forged_url["license"]["official_url"] = serde_json::json!("http://evil.example/lic");
    let forged_url_b64 = crate::licensing::sidecar::encode_raw_b64_for_test(
        &serde_json::to_vec(&forged_url).unwrap(),
    );
    assert!(
        decode_sidecar_header_b64(&forged_url_b64).is_err(),
        "sidecar decoder must reject non-canonical or non-https official_url"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn coherelabs_aya_expanse_base_model_prevents_mit_wrapper_laundering() {
    let resolved = intersect_model_licenses(
        "bartowski/aya-wrapper-GGUF",
        None,
        Some("mit"),
        &[
            "license:mit".to_string(),
            "base_model:quantized:CohereLabs/aya-expanse-32b".to_string(),
        ],
        false,
    );
    assert_eq!(resolved.license_id, "cc-by-nc-4.0");
    assert_eq!(resolved.commercial_use, CommercialUsePosture::NonCommercial);
    assert!(resolved.requires_explicit_consent);
}
