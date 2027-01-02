// crates/locaility-server/src/node/node_view_tests.rs
//! Unit tests for the shared node-view payload (issue #33): transport
//! classification, slot rollup, and the host/worker payload builder. Only
//! RFC 5737 documentation addresses appear here, and no test asserts on a
//! token or signing-key value.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde_json::{json, Value};

use super::*;
use crate::config::{Config, DiscoveryConfig, GatewayConfig, NodeConfig, SlotConfig};
use crate::controller::Controller;
use crate::state::AppState;

fn node(url: &str) -> NodeConfig {
    NodeConfig {
        url: url.to_string(),
        uuid: None,
        token_env: "LOCAILITY_NODE_TOKEN".to_string(),
        timeout_s: 900.0,
        node_id: None,
        allow_plaintext: false,
        ca_cert: None,
        signing_key_env: None,
        tags: Vec::new(),
        models: Vec::new(),
        weight: 1.0,
        priority: 0,
        enabled: true,
    }
}

fn slot_cfg(name: &str, node: Option<&str>, mem: f64, conc: usize) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        node: node.map(str::to_string),
        memory_gib: mem,
        max_concurrency: conc,
        ..Default::default()
    }
}

/// One scheduler slot entry in the shape of Slot::entry (scheduler.rs).
fn slot_entry(
    name: &str,
    node: &str,
    mem: f64,
    conc: u64,
    inflight: u64,
    model: Option<&str>,
) -> Value {
    json!({
        "name": name,
        "role": "general",
        "node": node,
        "memory_gib": mem,
        "max_concurrency": conc,
        "model": model,
        "state": "empty",
        "in_flight": inflight,
    })
}

/// A real AppState over `cfg` with a temp usage database, configured nodes
/// registered with the health monitor, and no discovery sources. The caller
/// owns the temp dir and removes it when done.
fn test_state(cfg: Config) -> (AppState, std::path::PathBuf) {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-node-view");
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let task_holds =
        crate::task_holds::TaskHolds::new(&dir.join("locaility.db"), 3600, 60, 60, 60, 5).unwrap();
    let cfg = Arc::new(RwLock::new(cfg));
    let scheduler = crate::scheduler::Scheduler::new(cfg.clone(), Controller::Static);
    let state = AppState::new(cfg, scheduler, Controller::Static, usage, task_holds, None);
    // Register configured nodes the way startup and /admin/reload do, so the
    // health snapshot includes them before any probe runs.
    let nodes = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .clone();
    state.node_health.sync_config(&nodes);
    (state, dir)
}

#[test]
fn classify_transport_matches_security_badges() {
    assert_eq!(classify_transport("https://node1.example:18770"), "https");
    assert_eq!(
        classify_transport("HTTPS://NODE1.EXAMPLE:443/health"),
        "https"
    );
    assert_eq!(
        classify_transport("http://127.0.0.1:18770"),
        "http-loopback"
    );
    assert_eq!(
        classify_transport("http://localhost:18770"),
        "http-loopback"
    );
    assert_eq!(classify_transport("http://[::1]:18770"), "http-loopback");
    assert_eq!(classify_transport("http://192.0.2.10:18770"), "http");
    assert_eq!(classify_transport("http://198.51.100.7/health"), "http");
}

#[test]
fn round_1_keeps_one_decimal() {
    assert_eq!(round_1(20.75), 20.8);
    assert_eq!(round_1(3.0), 3.0);
    assert_eq!(round_1(0.04), 0.0);
}

#[test]
fn slot_rollup_sums_and_dedups() {
    let slots = vec![
        slot_entry("s1", "local", 8.0, 2, 1, Some("qwen4")),
        slot_entry("s2", "w1", 16.0, 3, 2, Some("zephyr")),
        slot_entry("s3", "w1", 4.0, 1, 0, Some("qwen4")),
        slot_entry("s4", "w1", 2.0, 1, 0, Some("qwen4")),
        slot_entry("s5", "w2", 32.0, 4, 0, None),
        // A slot with no "node" key counts as local.
        json!({"name": "s6", "memory_gib": 2.0, "max_concurrency": 1, "in_flight": 0, "model": null}),
    ];
    let (names, mem, conc, inflight, models) = slot_rollup(&slots, "w1");
    assert_eq!(
        names,
        vec!["s2".to_string(), "s3".to_string(), "s4".to_string()]
    );
    assert_eq!(mem, 22.0);
    assert_eq!(conc, 5);
    assert_eq!(inflight, 2);
    assert_eq!(models, vec!["qwen4".to_string(), "zephyr".to_string()]);

    let (names, mem, conc, inflight, models) = slot_rollup(&slots, "local");
    assert_eq!(names, vec!["s1".to_string(), "s6".to_string()]);
    assert_eq!(mem, 10.0);
    assert_eq!(conc, 3);
    assert_eq!(inflight, 1);
    assert_eq!(models, vec!["qwen4".to_string()]);

    let (names, mem, conc, inflight, models) = slot_rollup(&slots, "w2");
    assert_eq!(names, vec!["s5".to_string()]);
    assert_eq!(mem, 32.0);
    assert_eq!(conc, 4);
    assert_eq!(inflight, 0);
    assert!(models.is_empty());
}

#[test]
fn signed_falls_back_to_token_env() {
    let _lock = crate::kit::test_env::lock_env();
    let _tok = crate::kit::test_env::EnvGuard::set("LOCAILITY_NODE_VIEW_TOK", "a,b");
    let mut n = node("http://192.0.2.11:18770");
    n.token_env = "LOCAILITY_NODE_VIEW_TOK".to_string();
    assert!(node_has_signing_key(&n));
    // A blank signing_key_env still falls back to the token env.
    n.signing_key_env = Some("   ".to_string());
    assert!(node_has_signing_key(&n));
    // A signing_key_env pointing at an unset var reports false; the value of
    // the fallback token env is never consulted.
    n.signing_key_env = Some("LOCAILITY_NODE_VIEW_ABSENT".to_string());
    assert!(!node_has_signing_key(&n));
}

#[test]
fn build_nodes_payload_reports_host_and_workers() {
    let _lock = crate::kit::test_env::lock_env();
    let _admin_tok = crate::kit::test_env::EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let _node_tok = crate::kit::test_env::EnvGuard::remove("LOCAILITY_NODE_TOKEN");
    let _sign_key = crate::kit::test_env::EnvGuard::remove("LOCAILITY_NODE_VIEW_KEY");
    let _view_tok = crate::kit::test_env::EnvGuard::remove("LOCAILITY_NODE_VIEW_TOK");

    let mut w1 = node("http://192.0.2.10:18770");
    w1.token_env = "LOCAILITY_NODE_VIEW_TOK".to_string();
    w1.signing_key_env = Some("LOCAILITY_NODE_VIEW_KEY".to_string());
    w1.tags = vec!["gpu".to_string()];
    w1.weight = 2.5;
    w1.priority = 7;
    w1.enabled = false;
    // Whitespace-only node_id: configured but not pinned.
    w1.node_id = Some("   ".to_string());
    let mut w2 = node("https://w2.example:18770");
    w2.node_id = Some("w2-id".to_string());
    let mut w3 = node("http://127.0.0.1:18770");
    w3.token_env = "LOCAILITY_NODE_VIEW_TOK".to_string();
    let mut nodes = BTreeMap::new();
    nodes.insert("w1".to_string(), w1);
    nodes.insert("w2".to_string(), w2);
    nodes.insert("w3".to_string(), w3);

    let cfg = Config {
        gateway: GatewayConfig {
            host: "127.0.0.1".to_string(),
            port: 18770,
            ..Default::default()
        },
        slots: vec![
            slot_cfg("host-a", None, 8.0, 2),
            slot_cfg("w1-a", Some("w1"), 16.0, 3),
            slot_cfg("w1-b", Some("w1"), 4.0, 1),
        ],
        nodes,
        discovery: DiscoveryConfig {
            mode: "file".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let (state, dir) = test_state(cfg);
    state
        .discovered_nodes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("w1".to_string());
    state
        .node_health
        .record_probe_ok_with_version("w1", Some("0.9.4"));
    // w1 carries a signing key; w2 and w3 fall back to the token env, which
    // is set only for w3's var.
    let _key = crate::kit::test_env::EnvGuard::set("LOCAILITY_NODE_VIEW_KEY", "test-signing-key");
    let _vtok = crate::kit::test_env::EnvGuard::set("LOCAILITY_NODE_VIEW_TOK", "a-token");

    let (host, entries) = build_nodes_payload(&state);
    let _ = std::fs::remove_dir_all(&dir);

    // Host summary: local slots only, no secrets, admin auth off.
    assert_eq!(host["name"], json!("local"));
    assert_eq!(host["role"], json!("host"));
    assert_eq!(host["state"], json!("healthy"));
    assert_eq!(host["version"], json!(crate::kit::VERSION));
    assert_eq!(host["url"], json!("http://127.0.0.1:18770"));
    assert_eq!(host["slots"], json!(["host-a"]));
    assert_eq!(host["memory_gib"], json!(8.0));
    assert_eq!(host["max_concurrency"], json!(2));
    assert_eq!(host["in_flight"], json!(0));
    assert_eq!(host["load_ratio"], json!(0.0));
    assert_eq!(host["models"], json!([]));
    assert_eq!(host["admin_auth"], json!(false));
    assert_eq!(host["discovery_mode"], json!("file"));

    assert_eq!(entries.len(), 3);
    let w1 = entries.iter().find(|e| e["name"] == "w1").unwrap();
    assert_eq!(w1["role"], json!("worker"));
    assert_eq!(w1["source"], json!("discovered"));
    assert_eq!(w1["tags"], json!(["gpu"]));
    assert_eq!(w1["weight"], json!(2.5));
    assert_eq!(w1["priority"], json!(7));
    assert_eq!(w1["enabled"], json!(false));
    assert_eq!(w1["memory_gib"], json!(20.0));
    assert_eq!(w1["max_concurrency"], json!(4));
    assert_eq!(w1["load_ratio"], json!(0.0));
    assert_eq!(w1["transport"], json!("http"));
    assert_eq!(w1["signed"], json!(true));
    assert_eq!(w1["identity_pinned"], json!(false));
    assert_eq!(w1["ca_verified"], json!(false));
    // Health-monitor keys survive the enrichment.
    assert_eq!(w1["state"], json!("healthy"));
    assert_eq!(w1["version"], json!("0.9.4"));
    assert!(w1["url"].is_string());
    assert!(w1.get("last_checked_at").is_some());

    let w2 = entries.iter().find(|e| e["name"] == "w2").unwrap();
    assert_eq!(w2["version"], Value::Null);
    assert_eq!(w2["role"], json!("worker"));
    assert_eq!(w2["source"], json!("static"));
    assert_eq!(w2["transport"], json!("https"));
    assert_eq!(w2["signed"], json!(false));
    assert_eq!(w2["identity_pinned"], json!(true));
    assert_eq!(w2["ca_verified"], json!(true));
    assert_eq!(w2["memory_gib"], json!(0.0));
    assert_eq!(w2["models"], json!([]));

    let w3 = entries.iter().find(|e| e["name"] == "w3").unwrap();
    assert_eq!(w3["transport"], json!("http-loopback"));
    assert_eq!(w3["signed"], json!(true));
    assert_eq!(w3["identity_pinned"], json!(false));
    assert_eq!(w3["ca_verified"], json!(false));

    // No secret material anywhere in the payload.
    let rendered = serde_json::to_string(&json!({"host": host, "nodes": entries})).unwrap();
    assert!(!rendered.contains("test-signing-key"));
    assert!(!rendered.contains("a-token"));
}

#[test]
fn build_nodes_payload_brackets_ipv6_host() {
    let _lock = crate::kit::test_env::lock_env();
    let _admin_tok = crate::kit::test_env::EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let cfg = Config {
        gateway: GatewayConfig {
            host: "::1".to_string(),
            port: 18770,
            ..Default::default()
        },
        ..Default::default()
    };
    let (state, dir) = test_state(cfg);
    let (host, entries) = build_nodes_payload(&state);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(host["url"], json!("http://[::1]:18770"));
    assert!(entries.is_empty());
}
