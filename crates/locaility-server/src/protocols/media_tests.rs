// crates/locaility-server/src/protocols/media_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and router integration tests for `/v1/images/generations`,
//! `/v1/audio/transcriptions` (multipart binary audio integrity), and
//! `/v1/audio/speech` modality-gated routing.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::Router;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::{extract_multipart_boundary, inspect_multipart_fields, rewrite_multipart_model_field};
use crate::config::{Config, ModelSpec, SlotConfig};
use crate::state::AppState;

#[test]
fn multipart_inspector_and_rewriter_preserve_non_utf8_binary_audio_bytes() {
    let bnd = "----LocailityBoundary987654";
    let ct = format!("multipart/form-data; boundary=\"{bnd}\"");
    assert_eq!(extract_multipart_boundary(&ct).as_deref(), Some(bnd));

    let raw_audio: &[u8] = &[0x52, 0x49, 0x46, 0x46, 0xFF, 0xFE, 0x00, 0x80, 0xAB, 0xCD];
    let mut payload = Vec::new();
    payload.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    payload.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    payload.extend_from_slice(raw_audio);
    payload.extend_from_slice(format!("\r\n--{bnd}\r\n").as_bytes());
    payload.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\nauto\r\n");
    payload.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    payload.extend_from_slice(
        b"Content-Disposition: form-data; name=\"prompt\"\r\n\r\nOpenUSD meeting notes\r\n",
    );
    payload.extend_from_slice(format!("--{bnd}--\r\n").as_bytes());

    let fields = inspect_multipart_fields(&payload, bnd.as_bytes());
    assert_eq!(fields.model.as_deref(), Some("auto"));
    assert_eq!(fields.prompt.as_deref(), Some("OpenUSD meeting notes"));

    let rewritten =
        rewrite_multipart_model_field(&Bytes::from(payload), bnd.as_bytes(), "whisper-v3");
    let after = inspect_multipart_fields(&rewritten, bnd.as_bytes());
    assert_eq!(after.model.as_deref(), Some("whisper-v3"));
    assert_eq!(after.prompt.as_deref(), Some("OpenUSD meeting notes"));
    // Confirm the exact raw non-UTF-8 audio slice survived bit-for-bit.
    assert!(rewritten.windows(raw_audio.len()).any(|w| w == raw_audio));
}

#[tokio::test]
async fn media_routes_enforce_strict_modality_gates_and_forward_binary_and_multipart() {
    // Spin up a lightweight mock media backend serving /v1/images/generations,
    // /v1/audio/transcriptions, and /v1/audio/speech.
    let mock_app = Router::new()
        .route(
            "/v1/images/generations",
            post(|body: Bytes| async move {
                let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                axum::Json(json!({
                    "created": 1,
                    "routed_model": v.get("model"),
                    "data": [{"b64_json": "iVBORw0KGgo="}]
                }))
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(|headers: axum::http::HeaderMap, body: Bytes| async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let bnd = extract_multipart_boundary(ct).unwrap_or_default();
                let fields = inspect_multipart_fields(&body, bnd.as_bytes());
                axum::Json(json!({
                    "text": "transcribed ok",
                    "routed_model": fields.model,
                    "bytes_len": body.len()
                }))
            }),
        )
        .route(
            "/v1/audio/speech",
            post(|| async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "audio/wav")],
                    Bytes::from_static(&[0x52, 0x49, 0x46, 0x46, 0x00, 0x01, 0xFF]),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-media-routes");
    let mut models = BTreeMap::new();
    // 1. Text-only coder LLM (must NEVER be picked for image_out / audio_in / audio_out!).
    models.insert(
        "qwen3-coder".into(),
        ModelSpec {
            url: Some(backend_url.clone()),
            memory_gib: 8.0,
            roles: vec!["code".into()],
            modalities: vec!["text".into(), "tool_calling".into()],
            ..ModelSpec::default()
        },
    );
    // 2. Image generator (`image_out`).
    models.insert(
        "flux-pixel".into(),
        ModelSpec {
            url: Some(backend_url.clone()),
            memory_gib: 8.0,
            facets: vec!["art-2d/raster/pixel-art".into()],
            modalities: vec!["image_out".into()],
            ..ModelSpec::default()
        },
    );
    // 3. Speech-to-text (`audio_in`).
    models.insert(
        "whisper-turbo".into(),
        ModelSpec {
            url: Some(backend_url.clone()),
            memory_gib: 3.0,
            facets: vec!["audio/speech/stt".into()],
            modalities: vec!["audio_in".into()],
            ..ModelSpec::default()
        },
    );

    let cfg = Config {
        runtime: "static".into(),
        slots: vec![SlotConfig {
            name: "slot1".into(),
            memory_gib: 24.0,
            ..SlotConfig::default()
        }],
        models,
        ..Config::default()
    };
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = crate::scheduler::Scheduler::new(
        Arc::clone(&cfg_arc),
        crate::controller::Controller::Static,
    );
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let holds =
        crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5).unwrap();
    let state = AppState::new(
        cfg_arc,
        sched,
        crate::controller::Controller::Static,
        usage,
        holds,
        None,
    );
    let app = crate::router(state);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gw_listener.local_addr().unwrap());
    let gw_handle = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });
    let client = crate::state::build_backend_client();

    // A. /v1/images/generations with model="auto" routes strictly to `flux-pixel` (not `qwen3-coder`).
    let img_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/images/generations"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "auto", "prompt": "16-bit pixel art sword icon"}).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(img_resp.status(), StatusCode::OK);
    let img_body: Value =
        serde_json::from_slice(&img_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(img_body["routed_model"], json!("flux-pixel"));

    // B. /v1/audio/transcriptions with multipart/form-data + omitted model routes to `whisper-turbo`.
    let bnd = "BoundaryTestAudio";
    let mut mp = Vec::new();
    mp.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    mp.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nRIFF\xFF\x00\r\n",
    );
    mp.extend_from_slice(format!("--{bnd}--\r\n").as_bytes());
    let stt_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/audio/transcriptions"))
                .header("host", "127.0.0.1")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={bnd}"),
                )
                .body(Full::new(Bytes::from(mp)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stt_resp.status(), StatusCode::OK);
    let stt_body: Value =
        serde_json::from_slice(&stt_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(stt_body["routed_model"], json!("whisper-turbo"));

    // C. /v1/audio/speech with model="auto" when NO `audio_out` model is configured MUST fail-closed (not route to qwen3-coder!).
    let tts_missing = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/audio/speech"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "auto", "input": "Hello world"}).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(tts_missing.status().is_client_error());

    gw_handle.abort();
    let _ = Body::empty();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn media_routes_track_active_serving_and_summarize_binary_outputs() {
    let mock_app = Router::new()
        .route(
            "/v1/audio/transcriptions",
            post(|| async move {
                tokio::time::sleep(std::time::Duration::from_millis(320)).await;
                axum::Json(json!({"text": "hello from whisper"}))
            }),
        )
        .route(
            "/v1/audio/speech",
            post(|| async move {
                tokio::time::sleep(std::time::Duration::from_millis(320)).await;
                (
                    [(axum::http::header::CONTENT_TYPE, "audio/wav")],
                    Bytes::from_static(&[0x52, 0x49, 0x46, 0x46, 0x00, 0x01, 0xFF, 0xFE]),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-media-live");
    let mut models = BTreeMap::new();
    models.insert(
        "whisper-turbo".into(),
        ModelSpec {
            url: Some(backend_url.clone()),
            memory_gib: 3.0,
            modalities: vec!["audio_in".into()],
            ..ModelSpec::default()
        },
    );
    models.insert(
        "piper-lessac".into(),
        ModelSpec {
            url: Some(backend_url),
            memory_gib: 1.0,
            modalities: vec!["audio_out".into()],
            ..ModelSpec::default()
        },
    );
    let cfg = Config {
        runtime: "static".into(),
        slots: vec![SlotConfig {
            name: "slot1".into(),
            memory_gib: 24.0,
            ..SlotConfig::default()
        }],
        models,
        ..Config::default()
    };
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = crate::scheduler::Scheduler::new(
        Arc::clone(&cfg_arc),
        crate::controller::Controller::Static,
    );
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let holds =
        crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5).unwrap();
    let state = AppState::new(
        cfg_arc,
        sched,
        crate::controller::Controller::Static,
        usage,
        holds,
        None,
    );
    let live_tracker = Arc::clone(&state.live);
    let app = crate::router(state);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gw_listener.local_addr().unwrap());
    let gw_handle = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });
    let client = crate::state::build_backend_client();

    // 1. Speech synthesis (/v1/audio/speech) reports active=true while running, then clean summary.
    let tts_url = format!("{gw_base}/v1/audio/speech");
    let client_c = client.clone();
    let tts_fut = tokio::spawn(async move {
        client_c
            .request(
                Request::builder()
                    .method("POST")
                    .uri(tts_url)
                    .header("host", "127.0.0.1")
                    .header("content-type", "application/json")
                    .body(Full::new(Bytes::from(
                        json!({"model": "piper-lessac", "input": "Welcome aboard"}).to_string(),
                    )))
                    .unwrap(),
            )
            .await
            .unwrap()
    });

    let mut saw_tts_active = false;
    for _ in 0..15 {
        let snap = live_tracker.snapshot();
        if snap.iter().any(|s| {
            s["slot"] == json!("slot1")
                && s["model"] == json!("piper-lessac")
                && s["active"] == json!(true)
                && s["done"] == json!(false)
                && s["prompt_preview"] == json!("Welcome aboard")
        }) {
            saw_tts_active = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let tts_resp = tts_fut.await.unwrap();
    assert_eq!(tts_resp.status(), StatusCode::OK);
    assert!(
        saw_tts_active,
        "LiveTracker must show active=true during /v1/audio/speech inference"
    );
    let after_tts = live_tracker.snapshot();
    assert_eq!(after_tts[0]["done"], json!(true));
    assert!(
        after_tts[0]["output"]
            .as_str()
            .is_some_and(|o| o.contains("audio")),
        "expected readable audio output summary, got {:?}",
        after_tts[0]["output"]
    );

    // 2. Multipart audio transcription (/v1/audio/transcriptions) reports active=true and final transcript.
    let bnd = "LiveAudioBoundary";
    let mut mp = Vec::new();
    mp.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    mp.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nRIFF\xFF\x00\r\n",
    );
    mp.extend_from_slice(format!("--{bnd}--\r\n").as_bytes());
    let stt_url = format!("{gw_base}/v1/audio/transcriptions");
    let client_c2 = client.clone();
    let stt_fut = tokio::spawn(async move {
        client_c2
            .request(
                Request::builder()
                    .method("POST")
                    .uri(stt_url)
                    .header("host", "127.0.0.1")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={bnd}"),
                    )
                    .body(Full::new(Bytes::from(mp)))
                    .unwrap(),
            )
            .await
            .unwrap()
    });

    let mut saw_stt_active = false;
    for _ in 0..15 {
        let snap = live_tracker.snapshot();
        if snap.iter().any(|s| {
            s["model"] == json!("whisper-turbo")
                && s["active"] == json!(true)
                && s["done"] == json!(false)
        }) {
            saw_stt_active = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let stt_resp = stt_fut.await.unwrap();
    assert_eq!(stt_resp.status(), StatusCode::OK);
    assert!(
        saw_stt_active,
        "LiveTracker must show active=true during /v1/audio/transcriptions inference"
    );
    let after_stt = live_tracker.snapshot();
    assert_eq!(after_stt[0]["output"], json!("hello from whisper"));

    gw_handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn media_routes_preserve_task_kind_header_and_isolate_failed_requests_from_base_scorecards() {
    let mock_app = Router::new()
        .route(
            "/v1/audio/speech",
            post(|| async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "audio/wav")],
                    Bytes::from_static(&[0x52, 0x49, 0x46, 0x46, 0x00, 0x01, 0xFF, 0xFE]),
                )
            }),
        )
        .route(
            "/v1/images/generations",
            post(|| async move {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(json!({
                        "error": {"message": "diffusion backend crashed"},
                        "usage": {"completion_tokens": 77, "total_tokens": 88}
                    })),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-media-task-kind-isolation");
    let cfg_val = json!({
        "runtime": "static",
        "slots": [{"name": "slot1", "device": "gpu", "memory_gib": 24.0}],
        "models": {
            "piper-url": {
                "url": backend_url,
                "memory_gib": 1.0,
                "modalities": ["audio_out"]
            },
            "flux-url": {
                "url": backend_url,
                "memory_gib": 8.0,
                "modalities": ["image_out"]
            }
        }
    });
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();
    let cfg = Config::from_value(&cfg_val).unwrap();
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = crate::scheduler::Scheduler::new(
        Arc::clone(&cfg_arc),
        crate::controller::Controller::Static,
    );
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let holds =
        crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5).unwrap();
    let state = AppState::new(
        cfg_arc,
        sched,
        crate::controller::Controller::Static,
        usage,
        holds,
        None,
    );
    let app = crate::router(state);
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gw_listener.local_addr().unwrap());
    let gw_handle = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, app).await;
    });
    let client = crate::state::build_backend_client();

    // 1. Caller-supplied X-LOCAILITY-Task-Kind on /v1/audio/speech must override default endpoint facet.
    let ok_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/audio/speech"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Task-Kind", "audio/speech/postprocess")
                .body(Full::new(Bytes::from(
                    json!({"model": "piper-url", "input": "Clean transcript ready"}).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    // 2. Upstream HTTP 500 on /v1/images/generations must not absorb positive completion_tokens or pollute base model_scorecards.
    let err_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/images/generations"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "flux-url", "prompt": "broken render"}).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(err_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let conn = crate::scorecard::store::open_readonly(&dir)
        .unwrap()
        .unwrap();
    let tts_tag: Option<String> = conn
        .query_row(
            "SELECT tag FROM usage WHERE endpoint = '/v1/audio/speech' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        tts_tag.as_deref(),
        Some("audio/speech/postprocess"),
        "X-LOCAILITY-Task-Kind must not be overwritten by default endpoint facet"
    );

    let err_tokens: Option<i64> = conn
        .query_row(
            "SELECT completion_tokens FROM usage WHERE endpoint = '/v1/images/generations' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        err_tokens, None,
        "failed 500 media response must never record positive completion_tokens"
    );

    let base_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM model_scorecards", [], |r| r.get(0))
        .unwrap_or(0);
    assert_eq!(
        base_count, 0,
        "media endpoint traffic (including URL-backed and 500 errors) must never pollute base model_scorecards"
    );

    gw_handle.abort();
    mock_srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
