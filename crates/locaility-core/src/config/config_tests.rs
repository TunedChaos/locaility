// crates/locaility-core/src/config/config_tests.rs
//! Unit tests for kit config loading, extracted from config.rs to keep that
//! file under the 750-line limit. Wired in via #[path = "config_tests.rs"].
use super::*;

#[test]
fn parses_json_with_defaults() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-json");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{
            "gateway": {"port": 1234},
            "slots": [{"name": "s1", "memory_gib": 10}],
            "models": {"alpha": {"memory_gib": 8, "url": "http://x"}}
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.runtime, "static");
    assert_eq!(cfg.gateway.port, 1234);
    assert_eq!(cfg.gateway.host, "127.0.0.1");
    assert_eq!(cfg.gateway.max_queue, 64);
    assert!(!cfg.gateway.forward_auth);
    assert_eq!(cfg.slots.len(), 1);
    assert_eq!(cfg.slots[0].role, "general");
    assert_eq!(cfg.slots[0].max_concurrency, 1);
    assert_eq!(cfg.models.len(), 1);
    assert_eq!(cfg.models["alpha"].url.as_deref(), Some("http://x"));
}

#[test]
fn parses_toml_and_list_models() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-toml");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(
        &path,
        r#"
runtime = "static"
[gateway]
port = 4321
forward_auth = true

[[slots]]
name = "s1"
memory_gib = 10.0

[[models]]
name = "alpha"
memory_gib = 8.0
url = "http://y"
"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.port, 4321);
    assert!(cfg.gateway.forward_auth);
    assert_eq!(cfg.models.len(), 1);
    assert_eq!(cfg.models["alpha"].url.as_deref(), Some("http://y"));
}

#[test]
fn ignores_unknown_fields() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-unknown");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{"totally_unknown": 1, "models": {"a": {"memory_gib": 1, "context": 99}}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.models.len(), 1);
}

#[test]
fn parses_secret_guard_and_cloud_rates() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-secrets");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{
            "gateway": {
                "secret_guard": "block",
                "cloud_input_usd_per_1m": 2.5,
                "cloud_output_usd_per_1m": 10.0
            }
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.secret_guard, "block");
    assert_eq!(cfg.gateway.cloud_input_usd_per_1m, 2.5);
    assert_eq!(cfg.gateway.cloud_output_usd_per_1m, 10.0);
}

#[test]
fn secret_guard_and_rates_default_when_absent() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-secrets-default");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.secret_guard, "redact");
    assert_eq!(cfg.gateway.cloud_input_usd_per_1m, 3.0);
    assert_eq!(cfg.gateway.cloud_output_usd_per_1m, 15.0);
}

#[test]
fn sanitize_thought_signatures_defaults_true_and_parses_false() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-sanitize");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert!(cfg.gateway.sanitize_thought_signatures);
    fs::write(
        &path,
        r#"{"gateway": {"sanitize_thought_signatures": false}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert!(!cfg.gateway.sanitize_thought_signatures);
}

#[test]
fn dashboard_live_content_defaults_by_host() {
    // Loopback hosts default to enabled; network hosts default to off.
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-live-default");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert!(cfg.dashboard_live_content_enabled());
    for (host, expected) in [
        ("127.0.0.1", true),
        ("::1", true),
        ("localhost", true),
        ("LOCALHOST", true),
        ("127.4.2.9", true),
        ("0.0.0.0", false),
        ("192.0.2.10", false),
        ("", false),
    ] {
        let mut cfg2 = cfg.clone();
        cfg2.gateway.host = host.to_string();
        assert_eq!(
            cfg2.dashboard_live_content_enabled(),
            expected,
            "host {host:?} default mismatch"
        );
    }
}

#[test]
fn parses_dashboard_live_content_override() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-live-override");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{"dashboard": {"live_content": false}, "gateway": {"host": "127.0.0.1"}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert!(!cfg.dashboard_live_content_enabled());
    fs::write(
        &path,
        r#"{"dashboard": {"live_content": true}, "gateway": {"host": "0.0.0.0"}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert!(cfg.dashboard_live_content_enabled());
}

#[test]
fn parses_distributed_slot_and_model_fields() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-dist");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{
            "slots": [
                {"name": "s1", "node": "worker-a", "gpus": [0, 1], "memory_gib": 136, "max_concurrency": 4, "tensor_parallel_size": 2, "pipeline_parallel_size": 1}
            ],
            "models": {
                "m1": {"memory_gib": 80, "pin": ["s1", "node:worker-a"], "max_replicas": 2}
            }
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.slots[0].node.as_deref(), Some("worker-a"));
    assert_eq!(cfg.slots[0].gpus, vec![Value::from(0), Value::from(1)]);
    assert_eq!(cfg.slots[0].pipeline_parallel_size, 1);
    assert_eq!(cfg.models["m1"].max_replicas, 2);
    assert!(cfg.models["m1"].pin.is_some());
}

#[test]
fn node_health_keys_default_and_parse() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-node-health");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.node_health_interval_s, 5.0);
    assert_eq!(cfg.gateway.node_health_timeout_s, 3.0);
    assert_eq!(cfg.gateway.node_failure_threshold, 2);
    fs::write(
        &path,
        r#"{"gateway": {"node_health_interval_s": 10.5, "node_health_timeout_s": 1.5, "node_failure_threshold": 3}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.node_health_interval_s, 10.5);
    assert_eq!(cfg.gateway.node_health_timeout_s, 1.5);
    assert_eq!(cfg.gateway.node_failure_threshold, 3);
}

#[test]
fn node_routing_fields_default_and_parse() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-node-routing");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    // Defaults: neutral weight, zero priority, enabled, no tags.
    fs::write(
        &path,
        r#"{"nodes": {"w1": {"url": "http://192.0.2.10:8080"}}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    let node = &cfg.nodes["w1"];
    assert!(node.tags.is_empty());
    assert_eq!(node.weight, 1.0);
    assert_eq!(node.priority, 0);
    assert!(node.enabled);
    // Explicit values parse.
    fs::write(
        &path,
        r#"{
            "nodes": {
                "w1": {"url": "http://192.0.2.10:8080", "tags": ["gpu", "fast"], "weight": 2.5, "priority": 5, "enabled": false}
            }
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    let node = &cfg.nodes["w1"];
    assert_eq!(node.tags, vec!["gpu".to_string(), "fast".to_string()]);
    assert_eq!(node.weight, 2.5);
    assert_eq!(node.priority, 5);
    assert!(!node.enabled);
}

#[test]
fn discovery_defaults_and_parse() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-discovery");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    // Defaults: static mode, no source, no seeds, no refresh.
    fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.discovery.mode, "static");
    assert_eq!(cfg.discovery.file, None);
    assert_eq!(cfg.discovery.env_var, None);
    assert!(cfg.discovery.seeds.is_empty());
    assert_eq!(cfg.discovery.refresh_s, 0.0);
    // Explicit values parse.
    fs::write(
        &path,
        r#"{
            "discovery": {
                "mode": "file",
                "file": "/etc/locaility/nodes.json",
                "seeds": ["192.0.2.10:8080", "worker-b"],
                "refresh_s": 60.0
            }
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.discovery.mode, "file");
    assert_eq!(
        cfg.discovery.file.as_deref(),
        Some("/etc/locaility/nodes.json")
    );
    assert_eq!(cfg.discovery.env_var, None);
    assert_eq!(
        cfg.discovery.seeds,
        vec!["192.0.2.10:8080".to_string(), "worker-b".to_string()]
    );
    assert_eq!(cfg.discovery.refresh_s, 60.0);
}

#[test]
fn replica_policy_defaults_and_parse() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-replica-policy");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"models": {"m1": {"memory_gib": 8}}}"#).unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.models["m1"].replica_policy, "spread");
    fs::write(
        &path,
        r#"{"models": {"m1": {"memory_gib": 8, "replica_policy": "pack"}}}"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.models["m1"].replica_policy, "pack");
}

#[test]
fn load_balancing_and_pools_parse_and_validate() {
    let dir = std::env::temp_dir().join("locaility-gateway-cfg-lb-pools");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(
        &path,
        r#"{
            "gateway": {
                "load_balancing": {
                    "mode": "weighted",
                    "min_samples": 5,
                    "affinity_max_wait_ms": 900
                }
            },
            "models": {
                "m1": {"memory_gib": 16},
                "m2": {"memory_gib": 8}
            },
            "pools": {
                "pool:code": {
                    "models": ["m1", "m2"],
                    "strategy": "quality_first",
                    "overflow_wait_ms": 3000
                }
            }
        }"#,
    )
    .unwrap();
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.gateway.load_balancing.mode, "weighted");
    assert_eq!(cfg.gateway.load_balancing.min_samples, 5);
    assert_eq!(cfg.gateway.load_balancing.affinity_max_wait_ms, 900);
    assert!(cfg.gateway.load_balancing.prefix_affinity);
    let pool = &cfg.pools["pool:code"];
    assert_eq!(pool.models, vec!["m1".to_string(), "m2".to_string()]);
    assert_eq!(pool.overflow_wait_ms, 3000);
    assert!(pool.advertise_in_models);

    // Invalid pool reference fails validation.
    fs::write(
        &path,
        r#"{
            "models": {"m1": {"memory_gib": 8}},
            "pools": {"pool:bad": {"models": ["m1", "missing"]}}
        }"#,
    )
    .unwrap();
    assert!(Config::load(&path).is_err());

    // Pool colliding with a model fails validation.
    fs::write(
        &path,
        r#"{
            "models": {"m1": {"memory_gib": 8}},
            "pools": {"m1": {"models": ["m1"]}}
        }"#,
    )
    .unwrap();
    assert!(Config::load(&path).is_err());

    // Invalid load_balancing mode fails validation.
    fs::write(
        &path,
        r#"{"gateway": {"load_balancing": {"mode": "invalid"}}}"#,
    )
    .unwrap();
    assert!(Config::load(&path).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn enforces_unique_slot_names_validates_uuids_and_sorts_local_then_worker_first() {
    use serde_json::json;

    // Duplicate slot names are rejected fail-closed.
    let dup_slots = json!({
        "slots": [
            {"name": "worker-gpu", "node": "w1", "memory_gib": 8.0},
            {"name": "worker-gpu", "node": "w2", "memory_gib": 8.0}
        ]
    });
    let err = Config::from_value(&dup_slots).unwrap_err();
    assert!(err.contains("duplicate slot name 'worker-gpu'"), "{err}");

    // Duplicate explicit slot UUIDs are rejected.
    let dup_uuid = json!({
        "slots": [
            {"name": "local-gpu", "uuid": "550e8400-e29b-41d4-a716-446655440000", "memory_gib": 16.0},
            {"name": "worker-gpu", "uuid": "550E8400-E29B-41D4-A716-446655440000", "memory_gib": 8.0}
        ]
    });
    assert!(Config::from_value(&dup_uuid).is_err());

    // Malformed UUID is rejected.
    let bad_uuid = json!({
        "slots": [{"name": "local-gpu", "uuid": "not-a-uuid", "memory_gib": 16.0}]
    });
    assert!(Config::from_value(&bad_uuid).is_err());

    // Valid config populates deterministic fallback UUIDs and sorts local-* -> worker-* -> custom.
    let valid = json!({
        "nodes": {
            "worker-a": {"url": "http://127.0.0.1:18770"}
        },
        "slots": [
            {"name": "custom-gpu", "device": "gpu", "memory_gib": 12.0},
            {"name": "worker-gpu", "node": "worker-a", "device": "gpu", "memory_gib": 8.0},
            {"name": "local-cpu", "device": "cpu", "memory_gib": 24.0},
            {"name": "local-gpu", "device": "gpu", "memory_gib": 20.0}
        ]
    });
    let cfg = Config::from_value(&valid).unwrap();
    let names: Vec<&str> = cfg.slots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["local-gpu", "local-cpu", "worker-gpu", "custom-gpu"]
    );
    assert!(crate::slot_identity::is_valid_uuid(&cfg.host_uuid()));
    assert!(crate::slot_identity::is_valid_uuid(
        &cfg.node_uuid("worker-a")
    ));
    for s in &cfg.slots {
        assert!(crate::slot_identity::is_valid_uuid(
            s.uuid.as_deref().unwrap_or("")
        ));
    }
}
