// crates/locaility-server/src/node/node_energy_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TDD tests for Phase 3 distributed worker (`locaility-node`) signed `GET /energy`,
//! local on-battery (`OB`/`LB`) GPU load gating, `node_energy_samples` SQLite
//! persistence, and coordinator fleet wall-draw rollup.

use std::fs;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::json;

use crate::config::NodeConfig;
use crate::events::EventBus;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, test_state_with_options};

#[test]
fn worker_signed_energy_endpoint_and_on_battery_load_block() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("node-energy-signed");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "runtime": "static",
                "slots": [{"name": "worker-gpu", "role": "small", "memory_gib": 6.0, "gpus": [0]}],
                "energy": {
                    "enabled": true,
                    "ups": {
                        "enabled": true,
                        "provider": "nut",
                        "tare_w": 30.0,
                        "unload_on_battery": true,
                        "low_battery_pct": 25.0
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let tok = "worker-test-secret-token-0123456789abcdef";
        let _te = EnvGuard::set("LOCAILITY_TEST_NODE_TOK_P3", tok);
        let _ee = EnvGuard::set("LOCAILITY_TEST_ENERGY", r#"{"gpu_w":45.0,"cpu_w":20.0}"#);
        let _ue = EnvGuard::set(
            "LOCAILITY_TEST_UPS",
            r#"{"state":"OL","wall_w":150.0,"battery_pct":100.0,"serial":"SECRET123"}"#,
        );

        let events = Arc::new(EventBus::new());
        let state = test_state_with_options(
            events,
            Some(tok),
            Some("worker-3900x"),
            dir.clone(),
            false,
            true,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, node_router(state, "127.0.0.1".to_string())).await;
        });

        // 1. Unsigned request to /energy must be rejected (401).
        let (status_unsigned, _) = crate::http_client::http_json(
            "GET",
            &format!("http://{addr}/energy"),
            &[("authorization", format!("Bearer {tok}"))],
            None,
            2.0,
        )
        .await
        .unwrap();
        assert_eq!(status_unsigned, StatusCode::UNAUTHORIZED.as_u16());

        // 2. Signed coordinator probe succeeds, reports tared host_wall_w (150 - 30 = 120), and omits serials.
        let node_cfg: NodeConfig = serde_json::from_value(json!({
            "url": format!("http://{addr}"),
            "token_env": "LOCAILITY_TEST_NODE_TOK_P3",
            "signing_key_env": "LOCAILITY_TEST_NODE_TOK_P3",
            "node_id": "worker-3900x",
            "allow_plaintext": true,
            "enabled": true
        }))
        .unwrap();
        let snap = crate::energy::fleet::probe_remote_node_energy("worker-3900x", &node_cfg, 2.0)
            .await
            .expect("signed /energy probe succeeds");
        assert_eq!(snap.wall_w, Some(150.0));
        assert_eq!(snap.host_wall_w, Some(120.0));
        assert_eq!(snap.gpu_w, Some(45.0));
        assert_eq!(snap.ups_state.as_deref(), Some("OL"));
        assert!(!snap.on_battery_active);
        let raw_json = serde_json::to_string(&snap).unwrap();
        assert!(!raw_json.contains("SECRET123"));

        // 3. Low-battery OB transition triggers worker load block (503 ups_on_battery on /load).
        let _ue_ob = EnvGuard::set(
            "LOCAILITY_TEST_UPS",
            r#"{"state":"OB","low_battery":true,"wall_w":140.0,"battery_pct":15.0}"#,
        );
        let snap_ob =
            crate::energy::fleet::probe_remote_node_energy("worker-3900x", &node_cfg, 2.0)
                .await
                .expect("signed /energy OB probe");
        assert!(snap_ob.on_battery_active);
        assert!(snap_ob.block_reason.is_some());

        let load_url = format!("http://{addr}/load");
        let load_body = br#"{"model":"qwen3-0.6b","slot":"worker-gpu"}"#;
        let hdrs = crate::node_transport::coordinator_headers(
            &node_cfg.token_env,
            node_cfg.signing_key_env.as_deref(),
            "POST",
            &load_url,
            load_body,
        );
        let hdr_refs: Vec<(&str, String)> =
            hdrs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let (status_load, err_json) = crate::http_client::http_json_bytes(
            "POST",
            &load_url,
            &hdr_refs,
            load_body.to_vec(),
            2.0,
        )
        .await
        .unwrap();
        assert_eq!(status_load, StatusCode::SERVICE_UNAVAILABLE.as_u16());
        assert_eq!(err_json["error"]["code"], "ups_on_battery");

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
        crate::energy::fleet::clear_fleet_snapshots();
    });
}

#[test]
fn worker_load_gate_boots_fail_closed_on_low_battery_and_clears_when_ups_disabled() {
    let _env_lock = lock_env();
    let dir = unique_temp_dir("node-ups-boot-gate");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "runtime": "static",
            "slots": [{"name": "worker-gpu", "role": "small", "memory_gib": 6.0, "gpus": [0]}],
            "energy": {
                "enabled": true,
                "ups": {
                    "enabled": true,
                    "provider": "nut",
                    "unload_on_battery": true,
                    "low_battery_pct": 25.0
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let _ue = EnvGuard::set(
        "LOCAILITY_TEST_UPS",
        r#"{"state":"OB","low_battery":true,"wall_w":140.0,"battery_pct":12.0}"#,
    );
    let state = test_state_with_options(
        Arc::new(EventBus::new()),
        Some("tok-boot-0123456789abcdef"),
        Some("worker-3900x"),
        dir.clone(),
        false,
        false,
    );

    // 1. Even before the background loop runs its first tick, load_block_reason must probe & block!
    let initial_blk = crate::node_energy::load_block_reason(&state);
    assert!(
        initial_blk.is_some(),
        "expected immediate boot-time OB LB load block, got None"
    );

    // 2. Flipping ups.enabled to false in config.json must immediately clear the stale block.
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "runtime": "static",
            "energy": { "enabled": true, "ups": { "enabled": false } }
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        crate::node_energy::load_block_reason(&state),
        None,
        "disabling energy.ups must clear stale block_reason"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fleet_summary_aggregates_local_and_worker_node_energy_samples() {
    crate::energy::fleet::clear_fleet_snapshots();
    let dir = unique_temp_dir("fleet-energy-rollup");
    fs::create_dir_all(&dir).unwrap();
    let db = crate::usage::UsageDb::new(&dir).unwrap();
    let conn = db.conn.lock().unwrap_or_else(|e| e.into_inner());
    let now = crate::energy::now_epoch();

    // Seed local host energy (0.5 kWh wall) and worker-rollup-node energy (0.3 kWh wall).
    crate::energy::insert_sample(
        &conn,
        &crate::energy::EnergySample {
            ts: now - 3600,
            gpu_w: Some(200.0),
            cpu_w: Some(50.0),
            total_w: Some(250.0),
            generation_w: None,
            net_w: None,
            interval_s: 10.0,
            gpu_wh: 0.0,
            cpu_wh: 0.0,
            generation_wh: 0.0,
            cpu_estimated: false,
            wall_w: Some(300.0),
            wall_wh: 0.0,
        },
    )
    .unwrap();
    crate::energy::insert_sample(
        &conn,
        &crate::energy::EnergySample {
            ts: now - 5,
            gpu_w: Some(200.0),
            cpu_w: Some(50.0),
            total_w: Some(250.0),
            generation_w: None,
            net_w: None,
            interval_s: 3595.0,
            gpu_wh: 200.0,
            cpu_wh: 50.0,
            generation_wh: 0.0,
            cpu_estimated: false,
            wall_w: Some(300.0),
            wall_wh: 500.0,
        },
    )
    .unwrap();

    crate::energy::fleet::insert_node_sample(
        &conn,
        &crate::energy::fleet::NodeEnergyRow {
            node: "worker-rollup-node".to_string(),
            ts: now - 3600,
            gpu_w: Some(110.0),
            cpu_w: Some(40.0),
            total_w: Some(150.0),
            wall_w: Some(200.0),
            tare_w: Some(0.0),
            interval_s: 10.0,
            gpu_wh: 0.0,
            cpu_wh: 0.0,
            wall_wh: 0.0,
            cpu_estimated: false,
            ups_state: Some("OL".to_string()),
            battery_pct: Some(100.0),
        },
    )
    .unwrap();
    crate::energy::fleet::insert_node_sample(
        &conn,
        &crate::energy::fleet::NodeEnergyRow {
            node: "worker-rollup-node".to_string(),
            ts: now - 5,
            gpu_w: Some(110.0),
            cpu_w: Some(40.0),
            total_w: Some(150.0),
            wall_w: Some(200.0),
            tare_w: Some(0.0),
            interval_s: 3595.0,
            gpu_wh: 110.0,
            cpu_wh: 40.0,
            wall_wh: 300.0,
            cpu_estimated: false,
            ups_state: Some("OL".to_string()),
            battery_pct: Some(100.0),
        },
    )
    .unwrap();

    let cfg = crate::energy::EnergyConfig {
        cost_per_kwh: Some(0.20),
        ..Default::default()
    };
    let payload = crate::energy::build_payload(&conn, &cfg, "24h", now, &dir).unwrap();
    let fleet_kwh = payload["fleet"]["wall_kwh"]
        .as_f64()
        .expect("fleet wall_kwh");
    // 0.5 kWh local + 0.3 kWh worker = 0.8 kWh total, * $0.20 = $0.16.
    assert!((fleet_kwh - 0.8).abs() < 1e-4, "got {fleet_kwh}");
    let fleet_cost = payload["fleet"]["wall_cost"]
        .as_f64()
        .expect("fleet wall_cost");
    assert!((fleet_cost - 0.16).abs() < 1e-4, "got {fleet_cost}");
    assert_eq!(payload["nodes"][0]["node"], "worker-rollup-node");

    let _ = fs::remove_dir_all(&dir);
    crate::energy::fleet::clear_fleet_snapshots();
}
