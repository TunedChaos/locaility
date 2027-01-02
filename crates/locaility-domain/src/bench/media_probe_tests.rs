// crates/locaility-domain/src/bench/media_probe_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and local HTTP router tests for WAV/PNG binary media benchmark verifiers.

use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::json;
use tokio::net::TcpListener;

use super::*;
use crate::bench::verify::Verifier;
use crate::state::build_backend_client;

const VALID_64X64_RED_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAT0lEQVR42u3PQQkAAAgEsAtx/eOZwwi+hcEKLNO+FgEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQGBywItD+Dx+ECPrQAAAABJRU5ErkJggg==";

#[test]
fn wav_verifier_checks_riff_pcm_duration_and_rejects_silence() {
    let tone = synthesize_sine_wav_16k_mono(440.0, 250, 0.5);
    let (ok, detail) = verify_wav_bytes(&tone, 200, 16_000, 0.05);
    assert!(ok, "expected valid tone WAV, got: {detail}");

    let silent = synthesize_sine_wav_16k_mono(440.0, 250, 0.0);
    let (ok_silent, detail_silent) = verify_wav_bytes(&silent, 200, 16_000, 0.01);
    assert!(!ok_silent, "silent WAV must fail: {detail_silent}");
    let (ok_zero_floor, detail_zero) = verify_wav_bytes(&silent, 200, 16_000, 0.0);
    assert!(
        !ok_zero_floor,
        "all-zero PCM WAV must fail even when min_rms is 0.0: {detail_zero}"
    );

    let (ok_short, _) = verify_wav_bytes(&tone, 500, 16_000, 0.05);
    assert!(!ok_short, "duration below threshold must fail");

    let (ok_trunc, _) = verify_wav_bytes(b"RIFF\x10\x00\x00\x00WAVE", 10, 8_000, 0.01);
    assert!(!ok_trunc, "truncated WAV header must fail");
}

#[test]
fn png_verifier_validates_b64_json_ihdr_dimensions_idat_and_iend() {
    let payload = serde_json::to_vec(&json!({
        "created": 1,
        "data": [{ "b64_json": VALID_64X64_RED_PNG_B64 }]
    }))
    .unwrap();

    let (ok, detail) = verify_png_response(&payload, 64, 64, 80);
    assert!(ok, "expected valid 64x64 PNG, got: {detail}");

    let (wrong_dim, detail_dim) = verify_png_response(&payload, 128, 128, 80);
    assert!(
        !wrong_dim,
        "mismatched IHDR dimensions must fail: {detail_dim}"
    );

    let bad_b64 = serde_json::to_vec(&json!({
        "data": [{ "b64_json": "not-base64!!!" }]
    }))
    .unwrap();
    assert!(!verify_png_response(&bad_b64, 64, 64, 10).0);
}

#[tokio::test]
async fn run_media_case_executes_stt_multipart_tts_wav_and_image_b64_endpoints() {
    let app = Router::new()
        .route(
            "/v1/audio/transcriptions",
            post(|body: Bytes| async move {
                let has_riff = body.windows(4).any(|w| w == b"RIFF");
                assert!(has_riff, "multipart upload must carry raw RIFF WAV bytes");
                Json(json!({ "text": "System ready." }))
            }),
        )
        .route(
            "/v1/audio/speech",
            post(|| async move {
                let wav = synthesize_sine_wav_16k_mono(440.0, 300, 0.4);
                let mut r = Response::new(Body::from(wav));
                *r.status_mut() = StatusCode::OK;
                r.headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
                r
            }),
        )
        .route(
            "/v1/images/generations",
            post(|| async move {
                Json(json!({
                    "created": 1,
                    "data": [{ "b64_json": VALID_64X64_RED_PNG_B64 }]
                }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = build_backend_client();

    let wav_bytes = synthesize_sine_wav_16k_mono(440.0, 120, 0.3);
    let wav_b64 = crate::licensing::sidecar::encode_raw_b64_for_test(&wav_bytes);
    let stt_case = BenchCase {
        id: "stt-1".into(),
        prompt: "transcribe".into(),
        verifier: Verifier::ContainsAll {
            contains: vec!["system".into(), "ready".into()],
            not_contains: vec![],
            case_sensitive: false,
            max_words: None,
        },
        tier: None,
        image_data_url: None,
        endpoint: Some("/v1/audio/transcriptions".into()),
        audio_wav_base64: Some(wav_b64),
        image_size: None,
    };
    let stt_res = run_media_case(&client, &base, "whisper-turbo", &stt_case).await;
    assert!(stt_res.passed, "stt failed: {:?}", stt_res);
    assert!(stt_res.completion_tokens > 0);

    let tts_case = BenchCase {
        id: "tts-1".into(),
        prompt: "System ready.".into(),
        verifier: Verifier::WavAudio {
            min_duration_ms: 200,
            min_sample_rate: 16_000,
            min_rms: 0.05,
        },
        tier: None,
        image_data_url: None,
        endpoint: Some("/v1/audio/speech".into()),
        audio_wav_base64: None,
        image_size: None,
    };
    let tts_res = run_media_case(&client, &base, "piper-lessac", &tts_case).await;
    assert!(tts_res.passed, "tts failed: {:?}", tts_res);
    assert!(tts_res.completion_tokens > 0);

    let img_case = BenchCase {
        id: "img-1".into(),
        prompt: "solid red square".into(),
        verifier: Verifier::PngImage {
            width: 64,
            height: 64,
            min_bytes: 80,
        },
        tier: None,
        image_data_url: None,
        endpoint: Some("/v1/images/generations".into()),
        audio_wav_base64: None,
        image_size: Some("64x64".into()),
    };
    let img_res = run_media_case(&client, &base, "sd15-q4", &img_case).await;
    assert!(img_res.passed, "img failed: {:?}", img_res);
    assert!(img_res.completion_tokens > 0);

    srv.abort();
}
