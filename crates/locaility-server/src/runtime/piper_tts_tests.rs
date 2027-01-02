// crates/locaility-server/src/runtime/piper_tts_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and cross-platform router tests for the zero-Python `piper` TTS bridge.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use axum::http::StatusCode;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::*;

async fn call_http(
    base: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> (StatusCode, String, Vec<u8>) {
    let client = crate::state::build_backend_client();
    let req = hyper::http::Request::builder()
        .method(method)
        .uri(format!("{base}{path}"))
        .header("content-type", "application/json")
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("build request");
    let resp = client.request(req).await.expect("send request");
    let status = resp.status();
    let ct = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let out = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec();
    (status, ct, out)
}

#[test]
fn maps_openai_speed_to_piper_length_scale_and_rejects_invalid_bounds() {
    assert!((speed_to_length_scale(None).unwrap() - 1.0).abs() < 1e-6);
    assert!((speed_to_length_scale(Some(2.0)).unwrap() - 0.5).abs() < 1e-6);
    assert!((speed_to_length_scale(Some(0.5)).unwrap() - 2.0).abs() < 1e-6);
    assert!(speed_to_length_scale(Some(0.1)).is_err());
    assert!(speed_to_length_scale(Some(5.0)).is_err());
    assert!(speed_to_length_scale(Some(f64::NAN)).is_err());
}

#[test]
fn probes_nested_hf_piper_onnx_snapshot_and_builds_bridge_argv() {
    let _env = crate::kit::test_env::lock_env();
    let hub = crate::kit::test_env::unique_temp_dir("piper-cached-onnx-hub");
    let nested = hub
        .join("models--rhasspy--piper-voices")
        .join("snapshots")
        .join("rev1")
        .join("en")
        .join("en_US")
        .join("lessac")
        .join("medium");
    fs::create_dir_all(&nested).unwrap();
    let onnx = nested.join("en_US-lessac-medium.onnx");
    let onnx_json = nested.join("en_US-lessac-medium.onnx.json");
    fs::write(&onnx, b"\x08\x07\x12\x04onnx").unwrap();
    fs::write(&onnx_json, b"{\"audio\":{\"sample_rate\":22050}}").unwrap();
    let _hub_guard = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &hub);

    let spec = ModelSpec {
        source: Some("rhasspy/piper-voices:en_US-lessac-medium".into()),
        runtime: Some("piper".into()),
        preset: BTreeMap::from([
            ("speaker".into(), json!(2)),
            ("noise_scale".into(), json!(0.667)),
        ]),
        ..ModelSpec::default()
    };
    let resolved = probe_cached_piper_onnx_path(&spec).expect("resolves nested .onnx");
    assert_eq!(resolved, onnx);
    assert!(probe_cached_piper_onnx_size_gib(&spec).unwrap() > 0.0);

    let cfg = Config::default();
    let argv = piper_bridge_argv(
        Path::new("/usr/local/bin/locaility-gateway"),
        "/opt/locaility/bin/piper",
        &cfg,
        "piper-lessac",
        &spec,
        18816,
        None,
    );
    assert_eq!(argv[0], "/usr/local/bin/locaility-gateway");
    assert_eq!(argv[1], "__tts-serve");
    let parsed = parse_tts_serve_args(&argv[2..]).expect("parse bridge args");
    assert_eq!(parsed.port, 18816);
    assert_eq!(parsed.model_id, "piper-lessac");
    assert_eq!(parsed.model_path, onnx.to_string_lossy());
    assert_eq!(parsed.piper_bin, "/opt/locaility/bin/piper");
    assert_eq!(parsed.speaker, Some(2));

    // Multi-voice HF repo must not match an uncached voice or report is_downloaded = true.
    let uncached_voice = ModelSpec {
        source: Some("rhasspy/piper-voices:de_DE-thorsten-medium".into()),
        runtime: Some("piper".into()),
        ..ModelSpec::default()
    };
    assert!(probe_cached_piper_onnx_path(&uncached_voice).is_none());
    assert!(!crate::runtime::is_downloaded(&uncached_voice));

    // Non-llamacpp media models must never pollute llama-server's shared models.ini.
    let mut ini_cfg = Config::default();
    ini_cfg.models.insert("piper-lessac".into(), spec);
    let rendered_ini = crate::runtime::render_models_ini(&ini_cfg);
    assert!(!rendered_ini.contains("[piper-lessac]"), "{rendered_ini}");
    assert!(!rendered_ini.contains("noise_scale"), "{rendered_ini}");

    // Multi-call worker/CLI aliases (`locaility-node`, `llm-use.exe`) must still route `__tts-serve`.
    assert_eq!(
        crate::cli_entry::dispatch_mode("locaility-node", Some("__tts-serve")),
        ("tts_serve", true)
    );
    assert_eq!(
        crate::cli_entry::dispatch_mode("llm-use.exe", Some("__tts-serve")),
        ("tts_serve", true)
    );
    let _ = fs::remove_dir_all(&hub);
}

#[tokio::test]
async fn piper_tts_router_serves_health_models_and_400_guards_cross_platform() {
    let cfg = Arc::new(TtsServeArgs {
        host: "127.0.0.1".into(),
        port: 0,
        model_id: "piper-lessac".into(),
        model_path: "voice.onnx".into(),
        piper_bin: "piper".into(),
        speaker: None,
        noise_scale: None,
        noise_w: None,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, build_tts_router(cfg)).await;
    });
    let base = format!("http://{addr}");

    let (st, _, hb) = call_http(&base, "GET", "/health", &[]).await;
    assert_eq!(st, StatusCode::OK);
    let hjson: Value = serde_json::from_slice(&hb).unwrap();
    assert_eq!(hjson["status"], "ok");

    let (mst, _, mb) = call_http(&base, "GET", "/v1/models", &[]).await;
    assert_eq!(mst, StatusCode::OK);
    let mjson: Value = serde_json::from_slice(&mb).unwrap();
    assert_eq!(mjson["data"][0]["id"], "piper-lessac");

    let (est, _, _) = call_http(&base, "POST", "/v1/audio/speech", br#"{"input":"   "}"#).await;
    assert_eq!(est, StatusCode::BAD_REQUEST);

    let (fst, _, _) = call_http(
        &base,
        "POST",
        "/v1/audio/speech",
        br#"{"input":"Hello","response_format":"mp3"}"#,
    )
    .await;
    assert_eq!(fst, StatusCode::BAD_REQUEST);

    for bad_fmt_body in [
        &br#"{"input":"Hello","response_format":123}"#[..],
        &br#"{"input":"Hello","response_format":["wav"]}"#[..],
        &br#"{"input":"Hello","response_format":true}"#[..],
    ] {
        let (bst, _, _) = call_http(&base, "POST", "/v1/audio/speech", bad_fmt_body).await;
        assert_eq!(
            bst,
            StatusCode::BAD_REQUEST,
            "non-string response_format must return HTTP 400"
        );
    }
    srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn piper_tts_router_synthesizes_multiline_wav_via_canonicalized_symlink() {
    use std::os::unix::fs::PermissionsExt;

    let dir = crate::kit::test_env::unique_temp_dir("piper-fake-bin-test");
    fs::create_dir_all(&dir).unwrap();
    let rt_dir = dir.join("rt");
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&rt_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let real_piper = rt_dir.join("piper-real.sh");
    let script = format!(
        "#!/usr/bin/env sh\n\
if [ \"$(uname -s)\" = \"Linux\" ]; then\n\
  case \":${{LD_LIBRARY_PATH:-}}:\" in\n\
    *\":{}:\"* ) ;;\n\
    * ) echo 'missing canonicalized rt_dir in LD_LIBRARY_PATH' >&2; exit 3 ;;\n\
  esac\n\
fi\n\
while IFS= read -r line || [ -n \"$line\" ]; do\n\
  printf 'RIFF(\\000\\000\\000WAVEfmt \\020\\000\\000\\000\\001\\000\\001\\000\"V\\000\\000D\\254\\000\\000\\002\\000\\020\\000data\\004\\000\\000\\000\\000@\\000\\300'\n\
done\n",
        rt_dir.display()
    );
    fs::write(&real_piper, script).unwrap();
    let mut perms = fs::metadata(&real_piper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&real_piper, perms).unwrap();
    let fake_piper = bin_dir.join("piper");
    std::os::unix::fs::symlink(&real_piper, &fake_piper).unwrap();

    let model_onnx = dir.join("voice.onnx");
    fs::write(&model_onnx, b"\x08\x07\x12\x04onnx").unwrap();

    let cfg = Arc::new(TtsServeArgs {
        host: "127.0.0.1".into(),
        port: 0,
        model_id: "piper-lessac".into(),
        model_path: model_onnx.to_string_lossy().to_string(),
        piper_bin: fake_piper.to_string_lossy().to_string(),
        speaker: None,
        noise_scale: None,
        noise_w: None,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, build_tts_router(cfg)).await;
    });
    let base = format!("http://{addr}");

    let (wst, wct, wav) = call_http(
        &base,
        "POST",
        "/v1/audio/speech",
        br#"{"model":"piper-lessac","input":"System ready.\nSecond sentence.","speed":1.2,"response_format":"wav"}"#,
    )
    .await;
    assert_eq!(wst, StatusCode::OK);
    assert_eq!(wct, "audio/wav");
    assert!(wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE");
    let riff_count = wav.windows(4).filter(|w| *w == b"RIFF").count();
    assert_eq!(
        riff_count, 1,
        "multi-line speech input must synthesize one unified WAV stream, got {riff_count} RIFF headers"
    );

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}
