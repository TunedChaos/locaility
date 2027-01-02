// gateway/src/runtime/tool_media_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for `tool_media` (`__tool-media-serve`), auto-projected
//! `tools.{3d,video-generation}` models, warm worker reuse, and shell/path-traversal safety.

use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::*;
use crate::config::Config;

#[test]
fn config_from_value_projects_3d_and_video_tools_without_overriding_explicit_models() {
    let raw = json!({
        "schema_version": 1,
        "models": {
            "custom-3d": {
                "url": "http://127.0.0.1:19999",
                "memory_gib": 5.0,
                "modalities": ["mesh_3d_out"]
            }
        },
        "tools": {
            "trellis-image-large": {
                "capabilities": ["3d"],
                "runtime": "python-venv",
                "venv": "/tmp/fake-state/tools/trellis-image-large",
                "model_repo": "microsoft/TRELLIS-image-large",
                "size_gib": 3.07,
                "run": "{venv}/bin/python {model_dir}/run.py --pretrained-model {model_dir} --output-dir {output} {input}"
            },
            "wan2.2-ti2v-5b": {
                "capabilities": ["video-generation"],
                "runtime": "python-venv",
                "venv": "/tmp/fake-state/tools/wan2.2-ti2v-5b",
                "model_repo": "unsloth/Wan2.2-TI2V-5B-GGUF",
                "size_gib": 1.33,
                "run": ""
            },
            "custom-3d": {
                "capabilities": ["3d"],
                "runtime": "python-venv",
                "venv": "/tmp/fake-state/tools/custom-3d",
                "model_repo": "stabilityai/stable-fast-3d",
                "size_gib": 2.5
            },
            "demucs": {
                "capabilities": ["stem-separation"],
                "runtime": "python-venv",
                "venv": "/tmp/fake-state/tools/demucs",
                "size_gib": 0.4
            }
        }
    });
    let cfg = Config::from_value(&raw).expect("parse config");

    let trellis = cfg
        .models
        .get("trellis-image-large")
        .expect("trellis-image-large auto-projected into cfg.models");
    assert_eq!(trellis.runtime.as_deref(), Some("tool_venv"));
    assert_eq!(
        trellis.source.as_deref(),
        Some("microsoft/TRELLIS-image-large")
    );
    assert!(trellis.modalities.iter().any(|m| m == "mesh_3d_out"));
    assert!(trellis
        .facets
        .iter()
        .any(|f| f == "spatial-3d/mesh/generation"));
    assert!(trellis.memory_gib >= 4.0);

    let wan = cfg
        .models
        .get("wan2.2-ti2v-5b")
        .expect("wan2.2-ti2v-5b auto-projected into cfg.models");
    assert_eq!(wan.runtime.as_deref(), Some("tool_venv"));
    assert!(wan.modalities.iter().any(|m| m == "video_out"));
    assert!(wan.facets.iter().any(|f| f == "video/generative/clip"));
    assert!(wan.memory_gib >= 6.0);

    let custom = cfg.models.get("custom-3d").expect("explicit custom-3d");
    assert_eq!(custom.url.as_deref(), Some("http://127.0.0.1:19999"));
    assert_ne!(custom.runtime.as_deref(), Some("tool_venv"));

    assert!(
        !cfg.models.contains_key("demucs"),
        "non-3d/video CLI tools must not be projected into cfg.models"
    );
}

#[test]
fn dispatch_mode_routes_tool_media_serve_across_all_multicall_aliases() {
    for alias in [
        "locaility-gateway",
        "locaility",
        "locaility-node",
        "llm-use",
        "llm-ask",
        "llm-find",
    ] {
        assert_eq!(
            crate::cli_entry::dispatch_mode(alias, Some("__tool-media-serve")),
            ("tool_media_serve", true),
            "alias {alias} must route __tool-media-serve directly"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn tool_media_serve_router_reuses_warm_worker_across_3d_requests_and_blocks_shell_injection()
{
    use std::os::unix::fs::PermissionsExt;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-media-warm");
    let venv = dir.join("venv");
    let bin = venv.join("bin");
    let model_dir = dir.join("model_snap");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();

    let pwn_marker = dir.join("pwned_marker");
    let log_prompts = dir.join("prompts.log");
    let fake_py = bin.join("python");
    let script = format!(
        "#!/bin/sh\n\
         while IFS= read -r line; do\n\
           printf '%s\\n' \"$line\" >> \"{}\"\n\
           out=$(printf '%s' \"$line\" | sed -n 's/.*\"output_path\":\"\\([^\"]*\\)\".*/\\1/p')\n\
           printf 'glTF\\002\\000\\000\\000\\034\\000\\000\\000JSON{{\"asset\":{{\"version\":\"2.0\"}}}}' > \"$out\"\n\
           printf '{{\"ok\":true,\"output_path\":\"%s\",\"engine\":\"mock_warm\",\"pid\":%s}}\\n' \"$out\" \"$$\"\n\
         done\n",
        log_prompts.display()
    );
    std::fs::write(&fake_py, script).unwrap();
    std::fs::set_permissions(&fake_py, std::fs::Permissions::from_mode(0o755)).unwrap();

    let app = build_tool_media_router(ToolMediaServeArgs {
        host: "127.0.0.1".to_string(),
        port: 0,
        model_id: "trellis-image-large".to_string(),
        capability: "3d".to_string(),
        venv_dir: venv,
        model_dir,
        run_template: String::new(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::state::build_backend_client();

    // 1. Health endpoint returns 200 OK immediately.
    let health_resp = client
        .request(
            Request::builder()
                .method("GET")
                .uri(format!("{base}/health"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);

    // 2. First 3D request with shell metacharacters in prompt executes cleanly without touching shell.
    let evil_prompt = format!(
        "crate\"; touch {} $(touch {}) `touch {}`",
        pwn_marker.display(),
        pwn_marker.display(),
        pwn_marker.display()
    );
    let r1 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{base}/v1/3d/generations"))
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "trellis-image-large",
                        "prompt": evil_prompt,
                        "format": "glb"
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let pid1 = r1
        .headers()
        .get("x-locaility-worker-pid")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(!pid1.is_empty(), "expected warm worker PID header");
    let b1 = r1.into_body().collect().await.unwrap().to_bytes();
    assert!(b1.starts_with(b"glTF"), "expected GLB magic");
    assert!(
        !pwn_marker.exists(),
        "shell metacharacters in prompt must never execute"
    );

    // 3. Second 3D request via multipart with path-traversal filename reuses the EXACT same warm worker PID.
    let bnd = "BndTraverse3D";
    let mut mp = Vec::new();
    mp.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    mp.extend_from_slice(
        b"Content-Disposition: form-data; name=\"image\"; filename=\"../../escaped.png\"\r\nContent-Type: image/png\r\n\r\n",
    );
    mp.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    mp.extend_from_slice(format!("\r\n--{bnd}--\r\n").as_bytes());

    let r2 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{base}/v1/3d/generations"))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={bnd}"),
                )
                .body(Full::new(Bytes::from(mp)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let pid2 = r2
        .headers()
        .get("x-locaility-worker-pid")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert_eq!(
        pid1, pid2,
        "warm media worker must stay resident across consecutive requests"
    );
    assert!(!dir.join("escaped.png").exists());

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn tool_media_serve_custom_run_template_executes_without_shell_and_supports_video_b64_json() {
    use std::os::unix::fs::PermissionsExt;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-media-tpl");
    let venv = dir.join("venv");
    let bin = venv.join("bin");
    let model_dir = dir.join("video_snap");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();

    let runner = dir.join("custom_vid_gen");
    std::fs::write(
        &runner,
        "#!/bin/sh\n\
         # $1 = model_dir, $2 = input/prompt, $3 = output_path\n\
         printf '\\000\\000\\000\\030ftypmp42\\000\\000\\000\\000mp42isom' > \"$3\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();

    let tpl = format!(
        "{} {{model_dir}} \"{{input}}\" {{output}}",
        runner.display()
    );
    let app = build_tool_media_router(ToolMediaServeArgs {
        host: "127.0.0.1".to_string(),
        port: 0,
        model_id: "wan2.2-ti2v-5b".to_string(),
        capability: "video-generation".to_string(),
        venv_dir: venv,
        model_dir,
        run_template: tpl,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::state::build_backend_client();

    let resp = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{base}/v1/videos/generations"))
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "wan2.2-ti2v-5b",
                        "prompt": "camera orbit $(exit 9)",
                        "response_format": "b64_json"
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_val: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let b64 = body_val
        .pointer("/data/0/b64_json")
        .and_then(Value::as_str)
        .expect("b64_json field");
    assert!(!b64.is_empty());
    assert_eq!(body_val.pointer("/data/0/format"), Some(&json!("mp4")));

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
