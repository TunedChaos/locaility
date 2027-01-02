// crates/locaility-domain/src/doctor_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility doctor`, including gateway-delegated remote node
//! `hardware_drift` checks and actionable 401 hints.

use super::*;
use axum::http::StatusCode;
use axum::{routing::get, Json, Router};

#[test]
fn version_status_variants() {
    assert_eq!(version_status("0.2.8", Some("0.2.8")).0, "ok");
    assert_eq!(version_status("0.2.8", Some("0.2.7")).0, "warn");
    assert_eq!(version_status("0.2.8", None).0, "warn");
}

#[test]
fn overall_prefers_fail_then_warn() {
    let ok = Check::new("a", "ok", "x");
    let warn = Check::new("b", "warn", "x");
    let fail = Check::new("c", "fail", "x");
    assert_eq!(overall(std::slice::from_ref(&ok)), "ok");
    assert_eq!(overall(&[ok.clone(), warn.clone()]), "warn");
    assert_eq!(overall(&[ok, warn, fail]), "fail");
}

#[test]
fn runtime_bin_mapping() {
    let mut cfg = Config {
        runtime: "static".into(),
        ..Default::default()
    };
    assert_eq!(runtime_bin_name(&cfg), None);
    cfg.runtime = "llamacpp".into();
    assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("llama-server"));
    cfg.runtime = "vllm".into();
    assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("vllm"));
    cfg.runtime = "sglang".into();
    assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("python3"));
    cfg.runtime = "mlx".into();
    assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("mlx_lm.server"));
    cfg.server_bin = Some("/opt/bin/custom".into());
    assert_eq!(runtime_bin_name(&cfg).as_deref(), Some("/opt/bin/custom"));
}

#[test]
fn parses_http_status_lines() {
    assert_eq!(parse_status_line("HTTP/1.1 200 OK\r\n"), Some(200));
    assert_eq!(parse_status_line("HTTP/1.0 503 Unavailable\n"), Some(503));
    assert_eq!(parse_status_line("not http at all"), None);
    assert_eq!(parse_status_line(""), None);
}

#[test]
fn sqlite_wal_check_on_temp_db() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-sqlite");
    assert_eq!(sqlite_wal_check(&dir).status, "warn");
    let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
    conn.pragma_update(None, "journal_mode", "wal").unwrap();
    conn.execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
    drop(conn);
    let check = sqlite_wal_check(&dir);
    assert_eq!(check.status, "ok", "{}", check.detail);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn hardware_drift_omitted_without_config_file() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-empty-drift");
    let checks = collect(&dir);
    assert_eq!(checks.len(), 8);
    assert!(checks.iter().all(|c| c.id != "hardware_drift"));
    assert!(checks.iter().all(|c| c.id != "systemd_linger"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn linger_check_maps_states_deterministically() {
    use crate::service::LingerState;
    assert_eq!(linger_check_from_state(&LingerState::Enabled).status, "ok");
    assert_eq!(
        linger_check_from_state(&LingerState::Disabled).status,
        "warn"
    );
    assert_eq!(
        linger_check_from_state(&LingerState::Unavailable("missing".into())).status,
        "warn"
    );
}

#[test]
fn ups_health_check_verifies_watts_and_warns_when_missing() {
    let _lock = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-ups");
    std::fs::write(
        dir.join("config.json"),
        r#"{"energy":{"ups":{"enabled":true,"provider":"nut"}}}"#,
    )
    .unwrap();
    {
        let _g = crate::kit::test_env::EnvGuard::set(
            "LOCAILITY_TEST_UPS",
            r#"{"state":"OL","wall_w":185.0,"battery_pct":100.0}"#,
        );
        let chk = ups_health_check(&dir).expect("ups_health present");
        assert_eq!(chk.status, "ok", "{}", chk.detail);
    }
    {
        let _g = crate::kit::test_env::EnvGuard::set(
            "LOCAILITY_TEST_UPS",
            r#"{"state":"OL","battery_pct":100.0}"#,
        );
        let chk = ups_health_check(&dir).expect("ups_health warn without watts");
        assert_eq!(chk.status, "warn", "{}", chk.detail);
        assert!(
            chk.detail.contains("locaility energy ups setup --apply"),
            "expected actionable setup --apply hint, got: {}",
            chk.detail
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn hardware_drift_reports_remote_downgrade_and_mixed_version_worker() {
    let down_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down_addr = down_listener.local_addr().unwrap();
    let down_app = Router::new().route(
        "/hardware",
        get(|| async {
            Json(json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "worker-cpu",
                "cpu_count": 8,
                "ram_total_bytes": 32u64 * (1u64 << 30),
                "ram_available_bytes": 16u64 * (1u64 << 30),
                "disk_free_bytes": 100u64 * (1u64 << 30),
                "gpus": [{"vendor": "nvidia", "index": 0, "name": "SmallGPU", "vram_total_mib": 12288, "vram_free_mib": 12288, "unified": false}],
                "gpu_count": 1,
                "profile": "llamacpp-single",
                "probed_at_ms": 1_730_000_000_000u64
            }))
        }),
    );
    let down_task = tokio::spawn(async move {
        let _ = axum::serve(down_listener, down_app).await;
    });

    let legacy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let legacy_addr = legacy_listener.local_addr().unwrap();
    let legacy_app = Router::new().route(
        "/hardware",
        get(|| async {
            Json(json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu_count": 8,
                "gpus": [{"vendor": "nvidia", "index": 0, "name": "LegacyGPU", "vram_total_mib": 24576}],
                "gpu_count": 1
            }))
        }),
    );
    let legacy_task = tokio::spawn(async move {
        let _ = axum::serve(legacy_listener, legacy_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-remote-drift");
    let cfg_json = json!({
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": 1 },
        "nodes": {
            "worker-down": {
                "url": format!("http://{down_addr}"),
                "allow_plaintext": true
            },
            "worker-legacy": {
                "url": format!("http://{legacy_addr}"),
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "slot-down", "node": "worker-down", "role": "general", "memory_gib": 20.0, "device": "gpu"},
            {"name": "slot-legacy", "node": "worker-legacy", "role": "general", "memory_gib": 20.0, "device": "gpu"}
        ]
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = Config::load(&dir.join("config.json")).unwrap();
    let check_dir = dir.clone();
    let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
        .await
        .unwrap()
        .expect("hardware_drift present");
    assert_eq!(check.status, "warn", "detail: {}", check.detail);
    assert!(
        check.detail.contains("worker-down") && check.detail.contains("downgrade"),
        "expected downgrade detail: {}",
        check.detail
    );
    assert!(
        check.detail.contains("worker-legacy") && check.detail.contains("unverified"),
        "expected unverified detail: {}",
        check.detail
    );

    down_task.abort();
    legacy_task.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn hardware_drift_ok_when_remote_node_matches_configured_slot() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/hardware",
        get(|| async {
            Json(json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "worker-cpu",
                "cpu_count": 8,
                "ram_total_bytes": 64u64 * (1u64 << 30),
                "ram_available_bytes": 32u64 * (1u64 << 30),
                "disk_free_bytes": 200u64 * (1u64 << 30),
                "gpus": [{"vendor": "nvidia", "index": 0, "name": "MatchedGPU", "vram_total_mib": 24576, "vram_free_mib": 24576, "unified": false}],
                "gpu_count": 1,
                "profile": "llamacpp-single",
                "probed_at_ms": 1_730_000_000_000u64
            }))
        }),
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-remote-ok");
    let cfg_json = json!({
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": 1 },
        "nodes": {
            "worker-ok": {
                "url": format!("http://{addr}"),
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "slot-ok", "node": "worker-ok", "role": "general", "memory_gib": 20.4, "device": "gpu"}
        ]
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = Config::load(&dir.join("config.json")).unwrap();
    let check_dir = dir.clone();
    let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
        .await
        .unwrap()
        .expect("hardware_drift present");
    assert_eq!(check.status, "ok", "detail: {}", check.detail);

    task.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn hardware_drift_uses_running_gateway_for_signed_remote_node() {
    // Worker rejects unauthenticated CLI probes with 401.
    let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_url = format!("http://{worker_addr}");
    let worker_app = Router::new().route("/hardware", get(|| async { StatusCode::UNAUTHORIZED }));
    let worker_task = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_app).await;
    });

    // Local gateway already holds the signing key and reports verified healthy hardware.
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let worker_url_clone = worker_url.clone();
    let gw_app = Router::new().route(
        "/admin/nodes",
        get(move || {
            let url = worker_url_clone.clone();
            async move {
                Json(json!({
                    "host": {"name": "local", "state": "healthy"},
                    "nodes": [{
                        "name": "worker-signed",
                        "url": url,
                        "state": "healthy",
                        "hardware": {
                            "verified": true,
                            "drift": []
                        }
                    }]
                }))
            }
        }),
    );
    let gw_task = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, gw_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-gw-ok");
    let cfg_json = json!({
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": gw_addr.port() },
        "nodes": {
            "worker-signed": {
                "url": worker_url,
                "signing_key_env": "LOCAILITY_DOCTOR_UNSET_SIGNING_KEY",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "worker-signed", "role": "small", "memory_gib": 6.0, "device": "gpu"}
        ]
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = Config::load(&dir.join("config.json")).unwrap();
    let check_dir = dir.clone();
    let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
        .await
        .unwrap()
        .expect("hardware_drift present");
    assert_eq!(check.status, "ok", "detail: {}", check.detail);

    worker_task.abort();
    gw_task.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn hardware_drift_surfaces_drift_reported_by_running_gateway() {
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_app = Router::new().route(
        "/admin/nodes",
        get(|| async {
            Json(json!({
                "host": {"name": "local", "state": "healthy"},
                "nodes": [{
                    "name": "worker-drift",
                    "url": "http://127.0.0.1:19999",
                    "state": "healthy",
                    "hardware": {
                        "verified": true,
                        "drift": [{
                            "kind": "downgrade",
                            "message": "node 'worker-drift' slot 'worker-gpu' configured for 12.0 GiB but live budget is 6.0 GiB"
                        }]
                    }
                }]
            }))
        }),
    );
    let gw_task = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, gw_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-gw-drift");
    let cfg_json = json!({
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": gw_addr.port() },
        "nodes": {
            "worker-drift": {
                "url": "http://127.0.0.1:19999",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "worker-drift", "role": "small", "memory_gib": 12.0, "device": "gpu"}
        ]
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = Config::load(&dir.join("config.json")).unwrap();
    let check_dir = dir.clone();
    let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
        .await
        .unwrap()
        .expect("hardware_drift present");
    assert_eq!(check.status, "warn", "detail: {}", check.detail);
    assert!(
        check.detail.contains("worker-drift") && check.detail.contains("live budget is 6.0 GiB"),
        "detail: {}",
        check.detail
    );

    gw_task.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn hardware_drift_adds_env_hint_on_401_when_gateway_offline() {
    let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_app = Router::new().route("/hardware", get(|| async { StatusCode::UNAUTHORIZED }));
    let worker_task = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("locaility-doctor-401-hint");
    let cfg_json = json!({
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": 1 },
        "nodes": {
            "worker-auth": {
                "url": format!("http://{worker_addr}"),
                "signing_key_env": "LOCAILITY_DOCTOR_MISSING_KEY_TEST",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "worker-auth", "role": "small", "memory_gib": 6.0, "device": "gpu"}
        ]
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = Config::load(&dir.join("config.json")).unwrap();
    let check_dir = dir.clone();
    let check = tokio::task::spawn_blocking(move || hardware_drift_check(&check_dir, &cfg))
        .await
        .unwrap()
        .expect("hardware_drift present");
    assert_eq!(check.status, "warn", "detail: {}", check.detail);
    assert!(
        check.detail.contains("401")
            && check
                .detail
                .contains("export LOCAILITY_DOCTOR_MISSING_KEY_TEST")
            && check.detail.contains("start the local gateway"),
        "expected env-var hint in detail: {}",
        check.detail
    );

    worker_task.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn hooks_and_mcp_audit_catches_retired_matchers_missing_eager_always_load_and_cursor_hooks() {
    let _lock = crate::kit::test_env::lock_env();
    let home = crate::kit::test_env::unique_temp_dir("locaility-doctor-hooks-home");
    let proj = crate::kit::test_env::unique_temp_dir("locaility-doctor-hooks-proj");
    let state = crate::kit::test_env::unique_temp_dir("locaility-doctor-hooks-state");
    let _h = crate::kit::test_env::EnvGuard::set("HOME", &home);

    // Seed broken Antigravity hooks (retired tool view_file, PreInvocation bloat, no mcp_.*),
    // Antigravity MCP missing eager:true, Claude MCP missing alwaysLoad:true, and Cursor dir without hooks.json.
    let agy_cfg = home.join(".gemini").join("config");
    std::fs::create_dir_all(&agy_cfg).unwrap();
    std::fs::write(
        agy_cfg.join("hooks.json"),
        json!({
            "locaility-enforce": {
                "PreInvocation": [{"command": "locaility hook pre-invocation"}],
                "PreToolUse": [{"matcher": "view_file|write_to_file", "hooks": [{"command": "locaility hook pre-tool-use"}]}]
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        agy_cfg.join("mcp_config.json"),
        json!({"mcpServers": {"locaility": {"command": "locaility-gateway", "args": ["mcp"]}}})
            .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude.json"),
        json!({"mcpServers": {"locaility": {"command": "locaility-gateway", "args": ["mcp"]}}})
            .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(proj.join(".cursor")).unwrap();
    std::fs::write(state.join("config.json"), "{}").unwrap();

    let rep = crate::hooks::audit::audit_hooks_and_mcp(&home, Some(&proj), true);
    assert!(!rep.ok);
    let codes: Vec<&str> = rep.findings.iter().map(|f| f.code.as_str()).collect();
    assert!(
        codes.contains(&"agy_retired_tool_matcher"),
        "codes: {codes:?}"
    );
    assert!(
        codes.contains(&"agy_pre_invocation_bloat"),
        "codes: {codes:?}"
    );
    assert!(
        codes.contains(&"agy_missing_mcp_matcher"),
        "codes: {codes:?}"
    );
    assert!(codes.contains(&"agy_mcp_missing_eager"), "codes: {codes:?}");
    assert!(
        codes.contains(&"claude_mcp_missing_always_load"),
        "codes: {codes:?}"
    );
    assert!(
        codes.contains(&"cursor_missing_project_hooks"),
        "codes: {codes:?}"
    );

    let doc_warn = crate::hooks::audit::doctor_check(&state).expect("hooks_and_mcp check");
    assert_eq!(doc_warn.id, "hooks_and_mcp");
    assert_eq!(doc_warn.status, "warn");

    // Repair all issues via the native installers and confirm clean audit + doctor ok.
    let _ = crate::hooks::install::run_platform_action(
        crate::hooks::install::HookPlatform::Antigravity,
        &agy_cfg.join("hooks.json"),
        "install",
        false,
    )
    .unwrap();
    let _ = crate::hooks::install::run_platform_action(
        crate::hooks::install::HookPlatform::Cursor,
        &proj.join(".cursor/hooks.json"),
        "install",
        false,
    )
    .unwrap();
    let _ = crate::harness::mcp_clients::run_mcp_client_action(
        crate::harness::mcp_clients::McpClientPlatform::Antigravity,
        &home,
        None,
        "install",
        false,
        false,
    )
    .unwrap();
    let _ = crate::harness::mcp_clients::run_mcp_client_action(
        crate::harness::mcp_clients::McpClientPlatform::Claude,
        &home,
        None,
        "install",
        false,
        false,
    )
    .unwrap();

    let clean = crate::hooks::audit::audit_hooks_and_mcp(&home, Some(&proj), true);
    assert!(clean.ok, "remaining findings: {:?}", clean.findings);
    let doc_ok = crate::hooks::audit::doctor_check(&state).expect("hooks_and_mcp check");
    assert_eq!(doc_ok.status, "ok", "{}", doc_ok.detail);

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&proj).ok();
    std::fs::remove_dir_all(&state).ok();
}

#[test]
fn connect_timeout_uses_fast_loopback_budget_and_full_lan_budget() {
    let loop_v4: std::net::SocketAddr = "127.0.0.1:29881".parse().unwrap();
    let loop_v6: std::net::SocketAddr = "[::1]:29881".parse().unwrap();
    let lan_v4: std::net::SocketAddr = "198.51.100.44:18770".parse().unwrap();
    assert_eq!(
        super::connect_timeout_for(&loop_v4),
        std::time::Duration::from_millis(250)
    );
    assert_eq!(
        super::connect_timeout_for(&loop_v6),
        std::time::Duration::from_millis(250)
    );
    assert_eq!(
        super::connect_timeout_for(&lan_v4),
        std::time::Duration::from_secs(2)
    );
}
