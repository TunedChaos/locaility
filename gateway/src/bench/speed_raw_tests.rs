// gateway/src/bench/speed_raw_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for raw `llama-bench` parsing, offline GGUF resolution, and
//! settings derivation (issue #85).

use super::*;
use serde_json::json;
use std::collections::BTreeMap;

fn json_fixture(
    model_type: &str,
    filename: &str,
    size: u64,
    params: u64,
    pp: f64,
    tg: f64,
    tg_std: f64,
) -> String {
    json!([
        {
            "build_commit": "ade310008",
            "build_number": 13146,
            "gpu_info": "Generic RDNA3 GPU (RADV NAVI31)",
            "backends": "Vulkan",
            "model_filename": filename,
            "model_type": model_type,
            "model_size": size,
            "model_n_params": params,
            "n_prompt": 512,
            "n_gen": 0,
            "avg_ts": pp,
            "stddev_ts": 10.5,
            "samples_ts": [pp]
        },
        {
            "build_commit": "ade310008",
            "build_number": 13146,
            "gpu_info": "Generic RDNA3 GPU (RADV NAVI31)",
            "backends": "Vulkan",
            "model_filename": filename,
            "model_type": model_type,
            "model_size": size,
            "model_n_params": params,
            "n_prompt": 0,
            "n_gen": 128,
            "avg_ts": tg,
            "stddev_ts": tg_std,
            "samples_ts": [tg]
        }
    ])
    .to_string()
}

#[test]
fn parses_all_five_dec_26_json_fixtures() {
    let cases = [
        (
            "qwen3 0.6B Q8_0",
            "Qwen3-0.6B-Q8_0.gguf",
            644_245_094,
            596_049_920,
            24557.0,
            571.9,
            0.8,
            "dense",
            "Q8_0",
        ),
        (
            "qwen 27B Q4_K_M",
            "Qwen3.8-27B-Q4_K_M.gguf",
            16_535_624_089,
            27_000_000_000,
            917.0,
            44.0,
            0.1,
            "dense",
            "Q4_K_M",
        ),
        (
            "qwen3-coder 30B-A3B Q4_K_XL",
            "Qwen3-Coder-30B-A3B-Q4_K_XL.gguf",
            17_716_740_096,
            30_500_000_000,
            4032.0,
            225.7,
            0.4,
            "moe",
            "Q4_K_XL",
        ),
        (
            "qwen4 35B-A3B IQ4_XS",
            "Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf",
            32_030_425_088,
            35_000_000_000,
            2899.0,
            128.7,
            0.19,
            "moe",
            "IQ4_XS",
        ),
        (
            "swift-qwen4 35B-A3B IQ4_XS",
            "Swift-Qwen4-35B-A3B-IQ4_XS-00001-of-00002.gguf",
            32_030_425_088,
            35_000_000_000,
            2867.0,
            129.0,
            0.21,
            "moe",
            "IQ4_XS",
        ),
    ];
    for (mtype, fname, size, params, pp, tg, std, arch, quant) in cases {
        let raw = json_fixture(mtype, fname, size, params, pp, tg, std);
        let m = parse_llama_bench_json(&raw).unwrap();
        assert!((m.pp_tok_s - pp).abs() < 1e-6, "{mtype}");
        assert!((m.tg_tok_s - tg).abs() < 1e-6, "{mtype}");
        assert!((m.tg_stddev.unwrap() - std).abs() < 1e-6, "{mtype}");
        assert_eq!(m.backend.as_deref(), Some("Vulkan"));
        assert_eq!(m.backend_build.as_deref(), Some("13146"));
        assert_eq!(m.arch, arch, "{mtype}");
        assert_eq!(m.quant.as_deref(), Some(quant), "{mtype}");
        assert_eq!(m.gpu_class.as_deref(), Some("RDNA3"));
    }
}

#[test]
fn parses_all_five_dec_26_markdown_fixtures() {
    let md = "\
| model                          |       size |     params | backend    | ngl |            test |                  t/s |
| ------------------------------ | ---------: | ---------: | ---------- | --: | --------------: | -------------------: |
| qwen3 0.6B Q8_0                |   0.60 GiB |   596.05 M | Vulkan     |  99 |           pp512 |     24557.00 ± 12.10 |
| qwen3 0.6B Q8_0                |   0.60 GiB |   596.05 M | Vulkan     |  99 |           tg128 |       571.90 ± 0.80  |
| qwen 27B Q4_K_M                |  15.40 GiB |    27.00 B | Vulkan     |  99 |           pp512 |       917.00 ± 2.00  |
| qwen 27B Q4_K_M                |  15.40 GiB |    27.00 B | Vulkan     |  99 |           tg128 |        44.00 ± 0.10  |
| qwen3-coder 30B-A3B Q4_K_XL    |  16.50 GiB |    30.50 B | Vulkan     |  99 |           pp512 |      4032.00 ± 9.00  |
| qwen3-coder 30B-A3B Q4_K_XL    |  16.50 GiB |    30.50 B | Vulkan     |  99 |           tg128 |       225.70 ± 0.40  |
| qwen4 35B-A3B IQ4_XS           |  29.80 GiB |    35.00 B | Vulkan     |  99 |           pp512 |      2899.00 +/- 4.0 |
| qwen4 35B-A3B IQ4_XS           |  29.80 GiB |    35.00 B | Vulkan     |  99 |           tg128 |      128.70 +/- 0.19 |
| swift-qwen4 35B-A3B IQ4_XS     |  29.80 GiB |    35.00 B | Vulkan     |  99 |           pp512 |      2867.00 ± 5.00  |
| swift-qwen4 35B-A3B IQ4_XS     |  29.80 GiB |    35.00 B | Vulkan     |  99 |           tg128 |       129.00 ± 0.21  |

build: ade310008 (13146)";
    let rows = parse_llama_bench_markdown(md).unwrap();
    assert_eq!(rows.len(), 10);
    assert!((rows[0].tok_s - 24557.0).abs() < 1e-6);
    assert!((rows[1].tok_s - 571.9).abs() < 1e-6);
    assert!((rows[3].tok_s - 44.0).abs() < 1e-6);
    assert!((rows[5].tok_s - 225.7).abs() < 1e-6);
    assert!((rows[7].tok_s - 128.7).abs() < 1e-6);
    assert!((rows[7].stddev.unwrap() - 0.19).abs() < 1e-6);
    assert!((rows[9].tok_s - 129.0).abs() < 1e-6);
    assert_eq!(rows[9].backend, "Vulkan");
}

#[test]
fn resolve_local_gguf_handles_shards_refs_and_excludes_aux() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-raw-hf");
    let repo_dir = dir.join("models--unsloth--Qwen4-35B-A3B-GGUF");
    let old_snap = repo_dir.join("snapshots").join("rev-main");
    let new_snap = repo_dir.join("snapshots").join("rev-newer");
    fs::create_dir_all(old_snap.join("UD-IQ4_XS")).unwrap();
    fs::create_dir_all(old_snap.join("MTP")).unwrap();
    fs::create_dir_all(new_snap.join("UD-IQ4_XS")).unwrap();
    fs::create_dir_all(repo_dir.join("refs")).unwrap();

    // refs/main must win over the newer snapshot directory.
    fs::write(repo_dir.join("refs").join("main"), "rev-main\n").unwrap();
    fs::write(
        old_snap
            .join("UD-IQ4_XS")
            .join("Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"),
        vec![1u8; 100],
    )
    .unwrap();
    fs::write(
        old_snap
            .join("UD-IQ4_XS")
            .join("Qwen4-35B-A3B-UD-IQ4_XS-00002-of-00002.gguf"),
        vec![2u8; 250],
    )
    .unwrap();
    // Auxiliary files must be excluded from selection and byte sum.
    fs::write(old_snap.join("mmproj-F16.gguf"), vec![3u8; 999]).unwrap();
    fs::write(
        old_snap.join("MTP").join("mtp-Qwen4-Q4_0.gguf"),
        vec![4u8; 888],
    )
    .unwrap();
    fs::write(
        new_snap.join("UD-IQ4_XS").join("wrong-snap-IQ4_XS.gguf"),
        vec![5u8; 777],
    )
    .unwrap();

    let spec = ModelSpec {
        source: Some("unsloth/Qwen4-35B-A3B-GGUF:IQ4_XS".to_string()),
        ..Default::default()
    };
    let resolved = resolve_local_gguf(&spec, &dir).unwrap();
    assert!(resolved
        .path
        .ends_with("Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"));
    assert_eq!(resolved.file_bytes, 350);
    assert_eq!(resolved.quant.as_deref(), Some("IQ4_XS"));
    assert_eq!(
        resolved.hf_repo.as_deref(),
        Some("unsloth/Qwen4-35B-A3B-GGUF")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolve_local_gguf_skips_external_and_uncached() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-raw-skip");
    let ext = ModelSpec {
        url: Some("https://example.invalid/v1".to_string()),
        ..Default::default()
    };
    assert!(resolve_local_gguf(&ext, &dir)
        .unwrap_err()
        .contains("external URL"));

    let missing = ModelSpec {
        source: Some("org/not-cached-model:Q4_K_M".to_string()),
        ..Default::default()
    };
    assert!(resolve_local_gguf(&missing, &dir)
        .unwrap_err()
        .contains("not cached"));

    let single_path = dir.join("tiny-Q8_0.gguf");
    fs::write(&single_path, vec![0u8; 42]).unwrap();
    let single = ModelSpec {
        source: Some(single_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let res = resolve_local_gguf(&single, &dir).unwrap();
    assert_eq!(res.file_bytes, 42);
    assert_eq!(res.quant.as_deref(), Some("Q8_0"));
    assert!(res.hf_repo.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cpu_profile_forces_ngl_zero() {
    let mut defaults = BTreeMap::new();
    defaults.insert("n-gpu-layers".to_string(), json!(99));
    defaults.insert("device".to_string(), json!("Vulkan0"));
    defaults.insert("threads".to_string(), json!(8));
    let cfg = Config {
        profile: Some("cpu".to_string()),
        defaults,
        ..Default::default()
    };
    let s = derive_raw_settings(&cfg, &ModelSpec::default(), 512, 128, 5);
    assert_eq!(s.ngl, 0);
    assert!(s.device.is_none());
    assert_eq!(s.threads, Some(8));
    let argv = llama_bench_argv(Path::new("model.gguf"), &s);
    assert!(argv.windows(2).any(|w| w == ["-ngl", "0"]));
    assert!(argv.contains(&"--offline".to_string()));
    assert!(!argv.contains(&"-dev".to_string()));
}

#[test]
fn raw_profile_support_classifies_all_profiles() {
    let dist = Config {
        profile: Some("distributed".to_string()),
        ..Default::default()
    };
    assert!(matches!(
        raw_profile_support(&dist),
        RawProfileSupport::Skip(_)
    ));

    let mlx = Config {
        profile: Some("mlx-apple".to_string()),
        runtime: "mlx".to_string(),
        ..Default::default()
    };
    assert_eq!(
        raw_profile_support(&mlx),
        RawProfileSupport::ExternalTool {
            tool: "mlx_lm.benchmark"
        }
    );

    let vllm = Config {
        profile: Some("multi-gpu".to_string()),
        runtime: "vllm".to_string(),
        ..Default::default()
    };
    assert_eq!(
        raw_profile_support(&vllm),
        RawProfileSupport::ExternalTool { tool: "vllm" }
    );

    let sglang = Config {
        profile: Some("multi-gpu".to_string()),
        runtime: "sglang".to_string(),
        ..Default::default()
    };
    assert_eq!(
        raw_profile_support(&sglang),
        RawProfileSupport::ExternalTool { tool: "sglang" }
    );

    let cpu = Config {
        profile: Some("cpu".to_string()),
        runtime: "llamacpp".to_string(),
        ..Default::default()
    };
    assert_eq!(raw_profile_support(&cpu), RawProfileSupport::LlamaBench);
}
