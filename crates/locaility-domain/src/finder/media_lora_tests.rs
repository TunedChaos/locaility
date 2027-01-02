// crates/locaility-domain/src/finder/media_lora_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `whispercpp`, `sdcpp`, `piper` ONNX, and LoRA `llm-find get` hygiene.

use std::fs::File;
use std::io::Write;

use serde_json::json;

use super::*;

#[test]
fn ggml_bin_magic_accepts_c_ggml_and_rejects_pickle_or_zip() {
    let dir = std::env::temp_dir().join(format!("locaility-ggml-magic-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    let ok_path = dir.join("ggml-base.en-q8_0.bin");
    File::create(&ok_path)
        .unwrap()
        .write_all(b"lmgg\x01\x00\x00\x00")
        .unwrap();
    assert!(verify_ggml_bin_magic(&ok_path).is_ok());

    let pickle_path = dir.join("pytorch_model.bin");
    File::create(&pickle_path)
        .unwrap()
        .write_all(b"\x80\x04\x95\x10\x00")
        .unwrap();
    assert!(verify_ggml_bin_magic(&pickle_path).is_err());

    let zip_path = dir.join("archive.bin");
    File::create(&zip_path)
        .unwrap()
        .write_all(b"PK\x03\x04\x14\x00")
        .unwrap();
    assert!(verify_ggml_bin_magic(&zip_path).is_err());

    assert!(is_allowed_whisper_ggml_bin(
        "ggml-large-v3-turbo-q5_0.bin",
        Some("whispercpp")
    ));
    assert!(!is_allowed_whisper_ggml_bin(
        "pytorch_model.bin",
        Some("whispercpp")
    ));
    assert!(!is_allowed_whisper_ggml_bin(
        "ggml-large-v3-turbo-q5_0.bin",
        None
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn selects_whisper_ggml_and_validates_lora_base_memory() {
    let siblings = json!([
        {"rfilename": "README.md", "size": 1200},
        {"rfilename": "ggml-base.en-q8_0.bin", "size": 81_000_000u64},
        {"rfilename": "ggml-large-v3-turbo-q5_0.bin", "size": 574_000_000u64}
    ]);
    let picked = select_media_or_fallback_gguf(
        siblings.as_array().unwrap(),
        Some("whispercpp"),
        Some("base.en-q8_0"),
        &[],
    )
    .unwrap()
    .unwrap();
    assert_eq!(picked.2, vec!["ggml-base.en-q8_0.bin".to_string()]);

    let cfg = json!({
        "models": {
            "qwen": { "memory_gib": 18.0, "size_gib": 15.43 }
        }
    });
    let combined =
        validate_and_estimate_lora_base(&cfg, "qwen-lora", "qwen", 512 * 1024 * 1024).unwrap();
    assert!((combined.unwrap() - 18.5).abs() < 0.05);
    assert!(validate_and_estimate_lora_base(&cfg, "qwen-lora", "missing-base", 1024).is_err());
}

#[test]
fn piper_onnx_allowlist_header_hygiene_companion_selection_and_modalities() {
    let dir = std::env::temp_dir().join(format!("locaility-piper-onnx-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    assert!(is_allowed_piper_onnx_artifact(
        "en/en_US/lessac/medium/en_US-lessac-medium.onnx",
        Some("piper")
    ));
    assert!(is_allowed_piper_onnx_artifact(
        "en/en_US/lessac/medium/en_US-lessac-medium.onnx.json",
        Some("piper")
    ));
    assert!(!is_allowed_piper_onnx_artifact(
        "en_US-lessac-medium.onnx",
        None
    ));
    assert!(!is_allowed_piper_onnx_artifact(
        "../en_US-lessac-medium.onnx",
        Some("piper")
    ));

    let onnx_ok = dir.join("voice.onnx");
    File::create(&onnx_ok)
        .unwrap()
        .write_all(b"\x08\x07\x12\x0cpiper-export")
        .unwrap();
    assert!(verify_media_artifact("voice.onnx", &onnx_ok).is_ok());

    let onnx_pickle = dir.join("pickle.onnx");
    File::create(&onnx_pickle)
        .unwrap()
        .write_all(b"\x80\x04\x95\x10\x00\x00\x00\x00")
        .unwrap();
    assert!(verify_media_artifact("pickle.onnx", &onnx_pickle).is_err());

    let json_ok = dir.join("voice.onnx.json");
    File::create(&json_ok)
        .unwrap()
        .write_all(b"{\"audio\":{\"sample_rate\":22050},\"num_symbols\":256}")
        .unwrap();
    assert!(verify_media_artifact("voice.onnx.json", &json_ok).is_ok());

    let json_bad = dir.join("bad.onnx.json");
    File::create(&json_bad)
        .unwrap()
        .write_all(b"not valid json")
        .unwrap();
    assert!(verify_media_artifact("bad.onnx.json", &json_bad).is_err());

    let siblings = json!([
        {"rfilename": "README.md", "size": 900},
        {"rfilename": "en/en_US/lessac/medium/en_US-lessac-medium.onnx", "size": 63_201_000u64},
        {"rfilename": "en/en_US/lessac/medium/en_US-lessac-medium.onnx.json", "size": 4_880u64}
    ]);
    let picked = select_media_or_fallback_gguf(
        siblings.as_array().unwrap(),
        Some("piper"),
        Some("en_US-lessac-medium"),
        &[],
    )
    .unwrap()
    .unwrap();
    assert_eq!(picked.1, 63_205_880);
    assert_eq!(
        picked.2,
        vec![
            "en/en_US/lessac/medium/en_US-lessac-medium.onnx".to_string(),
            "en/en_US/lessac/medium/en_US-lessac-medium.onnx.json".to_string(),
        ]
    );

    let missing_json_siblings = json!([
        {"rfilename": "en/en_US/lessac/medium/en_US-lessac-medium.onnx", "size": 63_201_000u64}
    ]);
    assert!(
        select_media_or_fallback_gguf(
            missing_json_siblings.as_array().unwrap(),
            Some("piper"),
            Some("en_US-lessac-medium"),
            &[],
        )
        .is_err(),
        "piper voice without companion .onnx.json must fail selection"
    );

    let mut entry = json!({"modalities": ["text"]});
    apply_media_lora_registration_fields(&mut entry, Some("piper"), None, None);
    assert_eq!(entry["runtime"], "piper");
    assert_eq!(entry["modalities"], json!(["audio_out"]));
    assert_eq!(entry["facets"], json!(["audio/speech/tts"]));

    let _ = std::fs::remove_dir_all(&dir);
}
