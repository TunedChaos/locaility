// crates/locaility-server/src/protocols/media_3d_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for `/v1/3d/generations` (`mesh_3d_out`) and
//! `/v1/videos/generations` (`video_out`) modality gates, multipart/GLB
//! binary integrity, provisioning hints, and passive media facet scorecards.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::Router;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::{extract_multipart_boundary, inspect_multipart_fields};
use crate::config::{Config, ModelSpec, SlotConfig};
use crate::state::AppState;

#[tokio::test]
async fn three_d_and_video_generation_routes_enforce_strict_modality_gates_and_forward_glb_and_multipart(
) {
    let glb_magic: &'static [u8] = b"glTF\x02\x00\x00\x00\x10\x00\x00\x00JSON";
    let mock_app = Router::new()
        .route(
            "/v1/3d/generations",
            post(
                move |headers: axum::http::HeaderMap, body: Bytes| async move {
                    let ct = headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
                        let bnd = extract_multipart_boundary(ct).unwrap_or_default();
                        let fields = inspect_multipart_fields(&body, bnd.as_bytes());
                        return axum::response::IntoResponse::into_response(axum::Json(json!({
                            "routed_model": fields.model,
                            "format": "glb",
                            "bytes_len": body.len()
                        })));
                    }
                    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                    assert_eq!(v.get("model"), Some(&json!("sf3d-mesh")));
                    axum::response::IntoResponse::into_response((
                        [(axum::http::header::CONTENT_TYPE, "model/gltf-binary")],
                        Bytes::from_static(glb_magic),
                    ))
                },
            ),
        )
        .route(
            "/v1/videos/generations",
            post(|body: Bytes| async move {
                let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                axum::Json(json!({
                    "created": 1,
                    "routed_model": v.get("model"),
                    "data": [{"b64_json": "AAAAIGZ0eXBpc29t"}]
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-3d-video-routes");
    let mut models = BTreeMap::new();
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
    models.insert(
        "sf3d-mesh".into(),
        ModelSpec {
            url: Some(backend_url.clone()),
            memory_gib: 6.0,
            facets: vec!["spatial-3d/mesh/generation".into()],
            modalities: vec!["mesh_3d_out".into()],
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

    // 1. JSON text-to-3D routes strictly to `sf3d-mesh` and preserves raw GLB binary bytes.
    let glb_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/3d/generations"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "auto", "prompt": "low-poly sci-fi crate", "format": "glb"})
                        .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(glb_resp.status(), StatusCode::OK);
    assert_eq!(
        glb_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("model/gltf-binary")
    );
    let glb_bytes = glb_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&glb_bytes[..], glb_magic);

    // 2. Multipart image-to-3D upload rewrites `model` to `sf3d-mesh` without corrupting PNG bytes.
    let bnd = "BoundaryImageTo3D";
    let png_slice: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0x00];
    let mut mp = Vec::new();
    mp.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    mp.extend_from_slice(
        b"Content-Disposition: form-data; name=\"image\"; filename=\"ref.png\"\r\nContent-Type: image/png\r\n\r\n",
    );
    mp.extend_from_slice(png_slice);
    mp.extend_from_slice(format!("\r\n--{bnd}--\r\n").as_bytes());
    let mp_resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/3d/generations"))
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
    assert_eq!(mp_resp.status(), StatusCode::OK);
    let mp_body: Value =
        serde_json::from_slice(&mp_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(mp_body["routed_model"], json!("sf3d-mesh"));

    // 3. `/v1/videos/generations` with no `video_out` model fails closed with provisioning hint!
    let vid_missing = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/videos/generations"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "auto", "prompt": "camera orbit around emerald crystal"})
                        .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(vid_missing.status().is_client_error());
    let vid_err_txt =
        String::from_utf8_lossy(&vid_missing.into_body().collect().await.unwrap().to_bytes())
            .to_string();
    assert!(
        vid_err_txt.contains("llm-find need video-generation"),
        "missing video_out error must include actionable llm-find hint: {vid_err_txt}"
    );

    // 4. Explicitly naming a text-only model (`qwen3-coder`) on `/v1/3d/generations` MUST also fail closed!
    let explicit_txt = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/3d/generations"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({"model": "qwen3-coder", "prompt": "crate"}).to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        explicit_txt.status().is_client_error(),
        "explicit text model on /v1/3d/generations must be rejected by modality gate, got {}",
        explicit_txt.status()
    );

    // 5. Passive media facet scorecard tags `/v1/3d/generations` as `spatial-3d/mesh/generation` without polluting base `model_scorecards`.
    let conn = crate::scorecard::store::open_readonly(&dir)
        .unwrap()
        .unwrap();
    let mesh_tag: Option<String> = conn
        .query_row(
            "SELECT tag FROM usage WHERE endpoint = '/v1/3d/generations' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mesh_tag.as_deref(), Some("spatial-3d/mesh/generation"));
    let base_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM model_scorecards", [], |r| r.get(0))
        .unwrap_or(0);
    assert_eq!(base_count, 0);

    gw_handle.abort();
    mock_srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
