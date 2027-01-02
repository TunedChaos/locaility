// crates/locaility-server/src/node/node_discovery_tests.rs
//! Unit tests for the pure discovery helpers (issue #1): document parsing,
//! merge precedence, and source selection. Tests that need a live AppState
//! (discover_into, probe_seeds, spawn_refresh) live with the integration
//! tests; only RFC 5737 documentation addresses appear here.

use super::*;
use crate::config::{Config, DiscoveryConfig};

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

fn cfg_with(discovery: DiscoveryConfig) -> Config {
    Config {
        discovery,
        ..Default::default()
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_object_form() {
    let value = json!({
        "nodes": {
            "worker-a": {"url": "http://192.0.2.10:8080"},
            "worker-b": {
                "url": "http://192.0.2.11:8080",
                "tags": ["gpu", "fast"],
                "weight": 2.5,
                "priority": 3,
                "enabled": false
            }
        }
    });
    let entries = parse_node_entries(&value).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, "worker-a");
    assert_eq!(entries[0].1.url, "http://192.0.2.10:8080");
    // Omitted fields take the NodeConfig defaults.
    assert!(entries[0].1.tags.is_empty());
    assert_eq!(entries[0].1.weight, 1.0);
    assert_eq!(entries[0].1.priority, 0);
    assert!(entries[0].1.enabled);
    assert_eq!(entries[1].0, "worker-b");
    assert_eq!(
        entries[1].1.tags,
        vec!["gpu".to_string(), "fast".to_string()]
    );
    assert_eq!(entries[1].1.weight, 2.5);
    assert_eq!(entries[1].1.priority, 3);
    assert!(!entries[1].1.enabled);
}

#[test]
fn parses_array_form() {
    let value = json!([
        {"name": "worker-a", "url": "http://192.0.2.10:8080"},
        {"name": "worker-b", "url": "http://192.0.2.11:8080", "weight": 0.5}
    ]);
    let entries = parse_node_entries(&value).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, "worker-a");
    assert_eq!(entries[1].0, "worker-b");
    assert_eq!(entries[1].1.weight, 0.5);
}

#[test]
fn rejects_bad_documents() {
    // "nodes" present but not an object.
    assert!(parse_node_entries(&json!({"nodes": []})).is_err());
    // Empty object: neither shape.
    assert!(parse_node_entries(&json!({})).is_err());
    // Top level scalar.
    assert!(parse_node_entries(&json!("nodes")).is_err());
    // Array entry not an object.
    assert!(parse_node_entries(&json!(["worker-a"])).is_err());
    // Array entry missing "name".
    assert!(parse_node_entries(&json!([{"url": "http://192.0.2.10:8080"}])).is_err());
    // Wrong field type.
    assert!(parse_node_entries(&json!({"nodes": {"a": {"url": 5}}})).is_err());
}

#[test]
fn merge_prefers_static_and_reports_names() {
    let mut static_nodes = BTreeMap::new();
    static_nodes.insert("dup".to_string(), node("http://192.0.2.10:8080"));
    static_nodes.insert("static-only".to_string(), node("http://192.0.2.11:8080"));
    let discovered = vec![
        ("dup".to_string(), node("http://198.51.100.5:8080")),
        ("new-node".to_string(), node("http://198.51.100.6:8080")),
    ];
    let (merged, added, overridden) = merge_nodes(&static_nodes, discovered);
    // The static entry wins on collision; the discovered copy never lands.
    assert_eq!(merged["dup"].url, "http://192.0.2.10:8080");
    assert_eq!(added, vec!["new-node".to_string()]);
    assert_eq!(overridden, vec!["dup".to_string()]);
    assert_eq!(merged.len(), 3);
    // The input map is not mutated.
    assert_eq!(static_nodes.len(), 2);
}

#[test]
fn merge_without_collisions_adds_everything() {
    let static_nodes = BTreeMap::new();
    let discovered = vec![
        ("worker-a".to_string(), node("http://192.0.2.10:8080")),
        ("worker-b".to_string(), node("http://192.0.2.11:8080")),
    ];
    let (merged, added, overridden) = merge_nodes(&static_nodes, discovered);
    assert_eq!(merged.len(), 2);
    assert_eq!(added.len(), 2);
    assert!(overridden.is_empty());
}

#[test]
fn static_mode_yields_nothing() {
    let cfg = cfg_with(DiscoveryConfig::default());
    assert!(discover_from_config(&cfg).unwrap().is_empty());
}

#[test]
fn file_mode_reads_source_file() {
    let dir = temp_dir("locaility-gateway-discovery-file");
    let path = dir.join("nodes.json");
    std::fs::write(
        &path,
        r#"{"nodes": {"worker-a": {"url": "http://192.0.2.10:8080"}}}"#,
    )
    .unwrap();
    let cfg = cfg_with(DiscoveryConfig {
        mode: "file".to_string(),
        file: Some(path.to_string_lossy().to_string()),
        ..Default::default()
    });
    let entries = discover_from_config(&cfg).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "worker-a");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_mode_errors_are_loud() {
    // mode "file" with no path is an error.
    let cfg = cfg_with(DiscoveryConfig {
        mode: "file".to_string(),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("discovery.file is unset"));
    // A missing file is an error.
    let cfg = cfg_with(DiscoveryConfig {
        mode: "file".to_string(),
        file: Some("/nonexistent/locaility-discovery/nodes.json".to_string()),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("cannot read discovery file"));
}

#[test]
fn env_mode_reads_var_and_errors() {
    const SET_VAR: &str = "LOCAILITY_TEST_DISCOVERY_SET_XYZ";
    // mode "env" with no env_var is an error.
    let cfg = cfg_with(DiscoveryConfig {
        mode: "env".to_string(),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("discovery.env_var is unset"));
    // An unset var is an error.
    let cfg = cfg_with(DiscoveryConfig {
        mode: "env".to_string(),
        env_var: Some("LOCAILITY_TEST_DISCOVERY_UNSET_XYZ".to_string()),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("is not set"));
    // A set var parses like the file source.
    std::env::set_var(
        SET_VAR,
        r#"[{"name": "worker-a", "url": "http://192.0.2.10:8080"}]"#,
    );
    let cfg = cfg_with(DiscoveryConfig {
        mode: "env".to_string(),
        env_var: Some(SET_VAR.to_string()),
        ..Default::default()
    });
    let entries = discover_from_config(&cfg).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "worker-a");
    // Invalid JSON in the var is an error.
    std::env::set_var(SET_VAR, "not json");
    let cfg = cfg_with(DiscoveryConfig {
        mode: "env".to_string(),
        env_var: Some(SET_VAR.to_string()),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("not valid JSON"));
    std::env::remove_var(SET_VAR);
}

#[test]
fn unknown_mode_is_an_error() {
    let cfg = cfg_with(DiscoveryConfig {
        mode: "kubernetes".to_string(),
        ..Default::default()
    });
    assert!(discover_from_config(&cfg)
        .unwrap_err()
        .contains("unknown discovery.mode"));
}
