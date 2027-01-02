// crates/locaility-cli/tests/live_active_serving.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests ensuring `/admin/live` and `/dashboard/ws` immediately report
//! slots as actively serving (`active: true`, `done: false`) while upstream backends
//! are evaluating prompts or generating non-streamed responses (before upstream HTTP
//! response headers arrive), across `/v1/chat/completions`, `/v1/messages`, and failover.

mod common;

use common::{get_req, post_json, FakeBackend, GatewayProc, WsClient};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn base_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {"queue_timeout_s": 5, "max_queue": 4},
        "slots": [
            {
                "name": "slot1",
                "role": "general",
                "memory_gib": 10,
                "max_concurrency": 1,
                "tensor_parallel_size": 1
            }
        ],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 0}
        }
    })
}

#[tokio::test]
async fn non_stream_chat_and_anthropic_show_active_serving_before_upstream_headers() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("live-nonstream", base_config(&fake.url), &[]).await;

    let mut ws = WsClient::connect(gw.port, "/dashboard/ws", &[])
        .await
        .expect("dashboard ws connects");
    let _initial = ws
        .recv_text(Duration::from_secs(5))
        .await
        .expect("initial snapshot");

    // 1. Non-streaming /v1/chat/completions where upstream takes 700ms before sending headers.
    let marker = "NONSTREAM-ACTIVE-4242";
    let prompt = format!("sleep:700 {marker}");
    let port = gw.port;
    let prompt_clone = prompt.clone();
    let req_handle = tokio::spawn(async move {
        post_json(
            port,
            "/v1/chat/completions",
            &json!({
                "model": "alpha",
                "messages": [{"role": "user", "content": prompt_clone}],
                "stream": false
            }),
            &[
                ("X-LOCAILITY-Task", "ask-live-test"),
                ("X-LOCAILITY-Task-Steps", "1"),
                ("X-LOCAILITY-Task-Step", "1"),
            ],
        )
        .await
    });

    // Poll /admin/live while the 700ms upstream inference is actively running.
    let mut saw_active_rest = false;
    let poll_deadline = Instant::now() + Duration::from_millis(550);
    while Instant::now() < poll_deadline {
        let live = get_req(gw.port, "/admin/live", &[]).await.json();
        if let Some(slots) = live["slots"].as_array() {
            if slots.iter().any(|s| {
                s["slot"] == json!("slot1")
                    && s["model"] == json!("alpha")
                    && s["active"] == json!(true)
                    && s["done"] == json!(false)
                    && s["phase"] == json!("processing")
                    && s["prompt"].as_str().is_some_and(|p| p.contains(marker))
            }) {
                saw_active_rest = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }

    // Also verify /dashboard/ws pushed an active live frame while in-flight.
    let mut saw_active_ws = false;
    let ws_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < ws_deadline && !saw_active_ws {
        let Some(frame) = ws.recv_text(Duration::from_millis(120)).await else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<Value>(&frame) else {
            continue;
        };
        let slots_opt = match msg["type"].as_str() {
            Some("live") => msg["slots"].as_array(),
            Some("snapshot") => msg["live"]["slots"].as_array(),
            _ => None,
        };
        if let Some(slots) = slots_opt {
            if slots
                .iter()
                .any(|s| s["active"] == json!(true) && s["done"] == json!(false))
            {
                saw_active_ws = true;
            }
        }
    }

    let resp = req_handle.await.expect("chat completion task");
    assert_eq!(resp.status, 200);
    assert!(
        saw_active_rest,
        "GET /admin/live must report active=true, done=false while non-stream inference is running"
    );
    assert!(
        saw_active_ws,
        "/dashboard/ws must push active=true, done=false while non-stream inference is running"
    );

    // After completion, the slot transitions to done=true with the final output text.
    let after = get_req(gw.port, "/admin/live", &[]).await.json();
    let slot_after = &after["slots"][0];
    assert_eq!(slot_after["done"], json!(true));
    assert_eq!(slot_after["active"], json!(false));
    assert_eq!(slot_after["output"], json!(format!("echo: {prompt}")));

    // 2. Non-streaming Anthropic /v1/messages also shows active=true during upstream prefill/generation.
    let anth_marker = "ANTHROPIC-ACTIVE-7777";
    let anth_prompt = format!("sleep:650 {anth_marker}");
    let anth_clone = anth_prompt.clone();
    let anth_handle = tokio::spawn(async move {
        post_json(
            port,
            "/v1/messages",
            &json!({
                "model": "alpha",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": anth_clone}],
                "stream": false
            }),
            &[],
        )
        .await
    });

    let mut saw_anth_active = false;
    let anth_deadline = Instant::now() + Duration::from_millis(520);
    while Instant::now() < anth_deadline {
        let live = get_req(gw.port, "/admin/live", &[]).await.json();
        if let Some(slots) = live["slots"].as_array() {
            if slots.iter().any(|s| {
                s["active"] == json!(true)
                    && s["done"] == json!(false)
                    && s["prompt"]
                        .as_str()
                        .is_some_and(|p| p.contains(anth_marker))
            }) {
                saw_anth_active = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
    let anth_resp = anth_handle.await.expect("anthropic task");
    assert_eq!(anth_resp.status, 200);
    assert!(
        saw_anth_active,
        "Anthropic /v1/messages must report active=true while upstream non-stream inference is running"
    );
}

#[tokio::test]
async fn llm_ask_streams_live_tokens_to_dashboard_ws_during_generation() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("live-llm-ask", base_config(&fake.url), &[]).await;
    // Copy config.json into state_dir so `locaility-gateway ask` resolves the running gateway.
    std::fs::copy(&gw.config_path, gw.state_dir.join("config.json")).expect("copy config");

    let mut ws = WsClient::connect(gw.port, "/dashboard/ws", &[])
        .await
        .expect("dashboard ws connects");
    let _initial = ws
        .recv_text(Duration::from_secs(5))
        .await
        .expect("initial snapshot");

    let marker = "LLMASK-LIVE-STREAM-8888";
    let prompt = format!("sleep:250 chunkgap:150 {marker}");
    let expected_full = format!("echo: {prompt}");
    let state_dir = gw.state_dir.clone();
    let prompt_arg = prompt.clone();

    let ask_task = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
            .args(["ask", "alpha", &prompt_arg])
            .env("LOCAILITY_STATE", &state_dir)
            .env_remove("LOCAILITY_ADMIN_TOKEN")
            .output()
            .expect("spawn locaility-gateway ask")
    });

    let mut saw_in_flight_partial = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !saw_in_flight_partial {
        let Some(frame) = ws.recv_text(Duration::from_millis(120)).await else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<Value>(&frame) else {
            continue;
        };
        let slots_opt = match msg["type"].as_str() {
            Some("live") => msg["slots"].as_array(),
            Some("snapshot") => msg["live"]["slots"].as_array(),
            _ => None,
        };
        if let Some(slots) = slots_opt {
            for s in slots {
                let out = s["output"].as_str().unwrap_or("");
                if s["active"] == json!(true)
                    && s["done"] == json!(false)
                    && !out.is_empty()
                    && out.len() < expected_full.len()
                    && expected_full.starts_with(out)
                {
                    saw_in_flight_partial = true;
                }
            }
        }
    }

    let out = ask_task.await.expect("join ask task");
    assert!(
        out.status.success(),
        "llm-ask failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected_full);
    assert!(
        saw_in_flight_partial,
        "llm-ask must stream partial tokens live to /dashboard/ws while active=true"
    );
}
