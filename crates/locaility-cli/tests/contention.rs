// crates/locaility-cli/tests/contention.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-agent contention: one agent's llm-use down or unload must not stop a
//! model another agent is using, and a closed stdout pipe must not abort.

mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::{get_req, post_json, FakeBackend, GatewayProc};
use serde_json::{json, Value};

fn base_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {"queue_timeout_s": 5, "max_queue": 3, "idle_timeout_s": 900},
        "slots": [{
            "name": "slot1",
            "role": "general",
            "memory_gib": 10,
            "max_concurrency": 1,
            "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 50},
        }
    })
}

async fn chat(port: u16, content: &str, agent: &str) -> common::HttpResponse {
    let body = json!({"model": "alpha", "messages": [{"role": "user", "content": content}]});
    post_json(
        port,
        "/v1/chat/completions",
        &body,
        &[("X-LOCAILITY-Agent", agent)],
    )
    .await
}

async fn slot_model(port: u16) -> Value {
    get_req(port, "/admin/slots", &[]).await.json()["slots"][0]["model"].clone()
}

fn cli(gw: &GatewayProc, args: &[&str]) -> (i32, String) {
    let dst = gw.state_dir.join("config.json");
    if !dst.exists() {
        std::fs::copy(&gw.config_path, &dst).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
        .arg("use")
        .args(args)
        .env("LOCAILITY_STATE", &gw.state_dir)
        .env_remove("LOCAILITY_AGENT")
        .env_remove("LOCAILITY_ADMIN_TOKEN")
        .output()
        .expect("run llm-use");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[tokio::test]
async fn down_from_agent_b_leaves_agent_a_mid_request_alone() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("contention-inflight", base_config(&fake.url), &[]).await;
    assert_eq!(chat(gw.port, "warm", "opencode").await.status, 200);

    // Agent A is mid-request.
    let port = gw.port;
    let a = tokio::spawn(async move { chat(port, "sleep:3000", "opencode").await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    let running = get_req(gw.port, "/admin/slots", &[]).await.json();
    assert_eq!(running["slots"][0]["in_flight"], 1, "{running}");

    // Agent B runs llm-use down.
    let (code, err) = cli(&gw, &["down"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("left loaded for other users"), "{err}");
    assert_eq!(slot_model(gw.port).await, "alpha");

    let ra = a.await.unwrap();
    assert_eq!(ra.status, 200, "{}", ra.text());

    // Between turns, A recently used the model: still kept.
    let (_, err) = cli(&gw, &["down"]);
    assert!(err.contains("recently_used"), "{err}");
    assert_eq!(slot_model(gw.port).await, "alpha");

    // The owner itself may unload its own recent use.
    let (_, err) = cli(&gw, &["down", "--agent", "opencode"]);
    assert!(!err.contains("left loaded"), "{err}");
    assert!(slot_model(gw.port).await.is_null());
}

#[tokio::test]
async fn force_down_stops_even_when_busy_and_unload_is_cooperative() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("contention-force", base_config(&fake.url), &[]).await;
    assert_eq!(chat(gw.port, "warm", "opencode").await.status, 200);

    let (_, err) = cli(&gw, &["unload"]);
    assert!(err.contains("left loaded for other users"), "{err}");
    assert_eq!(slot_model(gw.port).await, "alpha");

    let (code, err) = cli(&gw, &["down", "--force"]);
    assert_eq!(code, 0, "{err}");
    assert!(slot_model(gw.port).await.is_null());
}

#[tokio::test]
async fn other_tasks_hold_survives_a_bare_down() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("contention-hold", base_config(&fake.url), &[]).await;
    let body = json!({"model": "alpha", "messages": [{"role": "user", "content": "hold"}]});
    let r = post_json(
        gw.port,
        "/v1/chat/completions",
        &body,
        &[("X-LOCAILITY-Task", "task-a")],
    )
    .await;
    assert_eq!(r.status, 200);
    let (code, _) = cli(&gw, &["down", "--task", "task-b"]);
    assert_eq!(code, 0);
    let q = get_req(gw.port, "/admin/queue", &[]).await.json();
    let holds = q["holds"].as_array().cloned().unwrap_or_default();
    assert!(
        holds
            .iter()
            .any(|h| h["task_id"] == "task-a" || h["task"] == "task-a"),
        "{q}"
    );
}

#[test]
fn printing_commands_exit_cleanly_on_broken_pipe() {
    // Hermetic: a fresh HOME and state dir with no config, as on CI runners.
    let tmp = common::TempDir::new("broken-pipe");
    for args in [
        vec!["use", "status"],
        vec!["use", "list"],
        vec!["use", "--help"],
        vec!["--help"],
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
            .args(&args)
            .env("HOME", &tmp.path)
            .env("USERPROFILE", &tmp.path)
            .env("XDG_STATE_HOME", tmp.path.join("state"))
            .env("XDG_CONFIG_HOME", tmp.path.join("config"))
            .env("LOCAILITY_STATE", tmp.path.join("locaility"))
            .env_remove("LOCAILITY_GATEWAY_URL")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Close the read end before the child writes.
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?} exited with {}; stderr: {err}",
            out.status
        );
    }
}

#[test]
fn status_and_list_work_without_a_config() {
    let tmp = common::TempDir::new("no-config");
    for args in [vec!["use", "status"], vec!["use", "list"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
            .args(&args)
            .env("HOME", &tmp.path)
            .env("USERPROFILE", &tmp.path)
            .env("LOCAILITY_STATE", tmp.path.join("locaility"))
            .env_remove("LOCAILITY_GATEWAY_URL")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?} stderr: {err}");
        assert!(!out.stdout.is_empty(), "{args:?} printed nothing");
    }
}
