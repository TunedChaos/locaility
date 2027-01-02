// crates/locaility-cli/tests/distributed_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Distributed multi-node routing, file discovery, scale-out, and failover
//! integration tests (`cargo test --test distributed_fleet -- --nocapture`).
//!
//! - CI-safe tests run automatically on every `cargo test` using in-process
//!   worker endpoints and real `locaility-gateway` coordinator subprocesses.
//! - Hardware / live-LAN tests (`distributed_local_loopback_gguf_scaleout` and
//!   `distributed_network_multi_host_failover`) activate automatically when
//!   `LOCAILITY_DIST_TEST_MODEL` or `LOCAILITY_TEST_NODES` are set, and skip
//!   cleanly otherwise.

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{
    chat_req, free_port, get_req, post_json, preload_slot, FakeBackend, FakeNode, GatewayProc,
    NodeProc, TempDir,
};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerSpec {
    name: String,
    url: String,
}

#[derive(Debug, Clone)]
struct NetworkCoordinatorOpts {
    model: String,
    model_source: String,
    memory_gib: f64,
    token_env: Option<String>,
    signing_key_env: Option<String>,
    ca_cert: Option<String>,
    allow_plaintext: bool,
    dead_canary_port: Option<u16>,
}

fn parse_test_nodes(raw: &str) -> Result<Vec<WorkerSpec>, String> {
    let mut out = Vec::new();
    let mut seen_names = HashSet::new();
    let mut seen_urls = HashSet::new();
    for tok in raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (name, url_raw) = if let Some((n, u)) = tok.split_once('=') {
            (n.trim().to_string(), u.trim())
        } else if tok.starts_with("http://") || tok.starts_with("https://") {
            (format!("node-{}", out.len() + 1), tok)
        } else {
            return Err(format!(
                "invalid node spec '{tok}' (expected NAME=URL or http(s)://URL)"
            ));
        };
        let url = url_raw.trim_end_matches('/').to_string();
        if name.is_empty()
            || url.is_empty()
            || !(url.starts_with("http://") || url.starts_with("https://"))
        {
            return Err(format!("invalid node spec '{tok}'"));
        }
        if seen_names.contains(&name) || seen_urls.contains(&url) {
            continue;
        }
        seen_names.insert(name.clone());
        seen_urls.insert(url.clone());
        out.push(WorkerSpec { name, url });
    }
    Ok(out)
}

fn build_network_coordinator_config(
    backend_port: u16,
    nodes: &[WorkerSpec],
    opts: &NetworkCoordinatorOpts,
) -> Value {
    let mut nodes_map = Map::new();
    let mut slots = Vec::new();
    for spec in nodes {
        let mut node_obj = Map::new();
        node_obj.insert("url".into(), json!(spec.url));
        node_obj.insert("timeout_s".into(), json!(120));
        if let Some(te) = opts.token_env.as_deref().filter(|s| !s.is_empty()) {
            node_obj.insert("token_env".into(), json!(te));
        }
        if let Some(se) = opts.signing_key_env.as_deref().filter(|s| !s.is_empty()) {
            node_obj.insert("signing_key_env".into(), json!(se));
        }
        if let Some(ca) = opts.ca_cert.as_deref().filter(|s| !s.is_empty()) {
            node_obj.insert("ca_cert".into(), json!(ca));
        }
        if opts.allow_plaintext {
            node_obj.insert("allow_plaintext".into(), json!(true));
        }
        nodes_map.insert(spec.name.clone(), Value::Object(node_obj));
        slots.push(json!({
            "name": format!("slot-{}", spec.name),
            "node": spec.name,
            "role": "general",
            "memory_gib": opts.memory_gib,
            "max_concurrency": 1,
        }));
    }
    let mut max_replicas = nodes.len();
    if let Some(dead_port) = opts.dead_canary_port {
        max_replicas += 1;
        nodes_map.insert(
            "dead-canary".into(),
            json!({
                "url": format!("http://127.0.0.1:{dead_port}"),
                "timeout_s": 2,
            }),
        );
        slots.push(json!({
            "name": "slot-dead-canary",
            "node": "dead-canary",
            "role": "general",
            "memory_gib": opts.memory_gib,
            "max_concurrency": 1,
        }));
    }
    json!({
        "runtime": "llamacpp",
        "backend_port": backend_port,
        "gateway": {
            "host": "127.0.0.1",
            "node_health_interval_s": 0.5,
            "node_health_timeout_s": 0.5,
            "node_failure_threshold": 1,
        },
        "nodes": Value::Object(nodes_map),
        "slots": slots,
        "models": {
            opts.model.clone(): {
                "source": opts.model_source,
                "memory_gib": 1.0,
                "context": 2048,
                "max_replicas": max_replicas,
                "replica_policy": "spread",
            }
        }
    })
}

fn node_entry<'a>(snapshot: &'a Value, name: &str) -> Option<&'a Value> {
    snapshot["nodes"]
        .as_array()?
        .iter()
        .find(|n| n["name"].as_str() == Some(name))
}

fn check_node_metadata(
    snapshot: &Value,
    name: &str,
    want_source: &str,
    want_tags: &[&str],
    want_weight: f64,
) -> Result<(), String> {
    let Some(entry) = node_entry(snapshot, name) else {
        return Err(format!("node {name} missing from /admin/nodes: {snapshot}"));
    };
    if entry["source"].as_str() != Some(want_source) {
        return Err(format!("{name}: source != {want_source} in {entry}"));
    }
    if entry["enabled"].as_bool() != Some(true) {
        return Err(format!("{name}: enabled != true in {entry}"));
    }
    if entry["priority"].as_i64() != Some(0) {
        return Err(format!("{name}: priority != 0 in {entry}"));
    }
    let tags: Vec<&str> = entry["tags"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if tags != want_tags {
        return Err(format!("{name}: tags {tags:?} != {want_tags:?}"));
    }
    let weight = entry["weight"].as_f64().unwrap_or(-1.0);
    if (weight - want_weight).abs() > 1e-6 {
        return Err(format!("{name}: weight {weight} != {want_weight}"));
    }
    Ok(())
}

async fn wait_nodes_state(port: u16, targets: &[(&str, &str)], timeout: Duration) -> Value {
    let start = Instant::now();
    let mut last = Value::Null;
    while start.elapsed() < timeout {
        last = get_req(port, "/admin/nodes", &[]).await.json();
        let all_ok = targets.iter().all(|(name, want)| {
            node_entry(&last, name)
                .and_then(|n| n["state"].as_str())
                .is_some_and(|st| st == *want)
        });
        if all_ok {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for node states {targets:?}; last /admin/nodes: {last}");
}

fn run_shell_hook(cmd: &str) {
    let status = if cfg!(windows) {
        Command::new("cmd").args(["/C", cmd]).status()
    } else {
        Command::new("sh").args(["-c", cmd]).status()
    }
    .expect("spawn shell hook");
    assert!(status.success(), "hook command failed: {cmd}");
}

#[test]
fn parse_test_nodes_accepts_named_and_bare_urls_and_rejects_invalid() {
    let parsed = parse_test_nodes(
        "worker-a=https://host-a.example.test:18770/, http://127.0.0.1:18771/ worker-a=https://dup:18770",
    )
    .expect("valid specs");
    assert_eq!(
        parsed,
        vec![
            WorkerSpec {
                name: "worker-a".into(),
                url: "https://host-a.example.test:18770".into(),
            },
            WorkerSpec {
                name: "node-2".into(),
                url: "http://127.0.0.1:18771".into(),
            },
        ]
    );
    assert!(parse_test_nodes("bad-entry-without-scheme").is_err());
    assert!(parse_test_nodes("=http://127.0.0.1:18770").is_err());
    assert!(parse_test_nodes("worker-a=").is_err());
}

#[tokio::test]
async fn static_and_file_discovery_routing_metadata_and_dead_peer_failover() {
    let backend_a = FakeBackend::start().await;
    backend_a.state.delay_ms.store(40, Ordering::SeqCst);
    let backend_b = FakeBackend::start().await;
    backend_b.state.delay_ms.store(40, Ordering::SeqCst);
    let node_a = FakeNode::start(backend_a.url.clone(), 0).await;
    let node_b = FakeNode::start(backend_b.url.clone(), 0).await;

    let nodes = vec![
        WorkerSpec {
            name: "gpu-node".into(),
            url: node_a.base_url.clone(),
        },
        WorkerSpec {
            name: "cpu-node".into(),
            url: node_b.base_url.clone(),
        },
    ];
    let mut opts = NetworkCoordinatorOpts {
        model: "small".into(),
        model_source: "small".into(),
        memory_gib: 4.0,
        token_env: None,
        signing_key_env: None,
        ca_cert: None,
        allow_plaintext: false,
        dead_canary_port: None,
    };
    let backend_port = free_port();
    let cfg = build_network_coordinator_config(backend_port, &nodes, &opts);
    let gw = GatewayProc::start(
        "dist-fleet-static",
        cfg,
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;

    let snap = wait_nodes_state(
        gw.port,
        &[("gpu-node", "healthy"), ("cpu-node", "healthy")],
        Duration::from_secs(10),
    )
    .await;
    check_node_metadata(&snap, "gpu-node", "static", &[], 1.0).unwrap();
    check_node_metadata(&snap, "cpu-node", "static", &[], 1.0).unwrap();

    let disc_static = post_json(gw.port, "/admin/nodes/discover", &json!({}), &[]).await;
    assert_eq!(disc_static.status, 200);
    let disc_val = disc_static.json();
    assert_eq!(disc_val["discovery"]["mode"].as_str(), Some("static"));
    assert_eq!(disc_val["discovery"]["total_nodes"].as_u64(), Some(2));

    preload_slot(gw.port, "small", "slot-gpu-node").await;

    let mut seen_slots = HashSet::new();
    for round in 0..2 {
        let mut handles = Vec::new();
        for idx in 0..4 {
            let port = gw.port;
            let prompt = format!("round-{round}-req-{idx}");
            handles.push(tokio::spawn(async move {
                chat_req(port, "small", &prompt, &[]).await
            }));
        }
        for h in handles {
            let resp = h.await.unwrap();
            assert_eq!(resp.status, 200, "chat failed: {}", resp.text());
            if let Some(slot) = resp.header("x-locaility-slot") {
                seen_slots.insert(slot.to_string());
            }
        }
    }
    assert!(
        seen_slots.contains("slot-gpu-node") && seen_slots.contains("slot-cpu-node"),
        "expected requests across both worker slots, saw {seen_slots:?}"
    );

    opts.dead_canary_port = Some(free_port());
    let cfg_dead = build_network_coordinator_config(backend_port, &nodes, &opts);
    gw.write_config(&cfg_dead);
    let reload = post_json(gw.port, "/admin/reload", &json!({}), &[]).await;
    assert_eq!(reload.status, 200, "reload failed: {}", reload.text());
    wait_nodes_state(
        gw.port,
        &[
            ("gpu-node", "healthy"),
            ("cpu-node", "healthy"),
            ("dead-canary", "down"),
        ],
        Duration::from_secs(10),
    )
    .await;
    let post_canary = chat_req(gw.port, "small", "surviving-peer-check", &[]).await;
    assert_eq!(post_canary.status, 200);
    assert_ne!(
        post_canary.header("x-locaility-slot"),
        Some("slot-dead-canary")
    );
    drop(gw);

    // File-discovery coordinator check (tags, weights, and healthy seed probes).
    let disc_dir = TempDir::new("dist-fleet-disc");
    let disc_file = disc_dir.path.join("discovery.json");
    fs::write(
        &disc_file,
        serde_json::to_vec_pretty(&json!({
            "nodes": {
                "gpu-node": {"url": node_a.base_url, "tags": ["gpu"], "weight": 2},
                "cpu-node": {"url": node_b.base_url, "tags": ["cpu"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let disc_cfg = json!({
        "runtime": "llamacpp",
        "backend_port": free_port(),
        "gateway": {
            "host": "127.0.0.1",
            "node_health_interval_s": 0.5,
            "node_health_timeout_s": 0.5,
            "node_failure_threshold": 1,
        },
        "preferences": {
            "networked_nodes": "on"
        },
        "discovery": {
            "mode": "file",
            "file": disc_file,
            "seeds": ["gpu-node", "cpu-node"]
        },
        "slots": [
            {"name": "gpu", "node": "gpu-node", "role": "general", "memory_gib": 4.0, "max_concurrency": 1},
            {"name": "cpu", "node": "cpu-node", "role": "general", "memory_gib": 4.0, "max_concurrency": 1}
        ],
        "models": {
            "small": {"source": "small", "memory_gib": 1.0, "context": 2048, "max_replicas": 2}
        }
    });
    let gw_disc = GatewayProc::start(
        "dist-fleet-file-disc",
        disc_cfg.clone(),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    fs::write(
        gw_disc.state_dir.join("config.json"),
        r#"{"preferences":{"networked_nodes":"on"}}"#,
    )
    .unwrap();
    let disc_resp = post_json(gw_disc.port, "/admin/nodes/discover", &json!({}), &[]).await;
    assert_eq!(
        disc_resp.status,
        200,
        "discover failed: {}",
        disc_resp.text()
    );
    let disc_body = disc_resp.json();
    assert_eq!(disc_body["discovery"]["mode"].as_str(), Some("file"));
    assert_eq!(disc_body["discovery"]["total_nodes"].as_u64(), Some(2));
    let seeds = disc_body["seeds"].as_array().expect("seeds array");
    assert_eq!(seeds.len(), 2);
    assert!(seeds.iter().all(|s| s["ok"].as_bool() == Some(true)));
    let nodes_disc = wait_nodes_state(
        gw_disc.port,
        &[("gpu-node", "healthy"), ("cpu-node", "healthy")],
        Duration::from_secs(10),
    )
    .await;
    check_node_metadata(&nodes_disc, "gpu-node", "discovered", &["gpu"], 2.0).unwrap();
    check_node_metadata(&nodes_disc, "cpu-node", "discovered", &["cpu"], 1.0).unwrap();
}

#[tokio::test]
async fn distributed_local_loopback_gguf_scaleout() {
    let model_path = std::env::var("LOCAILITY_DIST_TEST_MODEL").unwrap_or_default();
    if model_path.is_empty() || !Path::new(&model_path).is_file() {
        eprintln!(
            "SKIP: distributed_local_loopback_gguf_scaleout: set LOCAILITY_DIST_TEST_MODEL=/path/to/small.gguf to run live local GGUF scale-out"
        );
        return;
    }
    let bytes = fs::metadata(&model_path).expect("stat gguf").len();
    let size_gib = ((bytes as f64 / 1_073_741_824.0) * 100.0).ceil() / 100.0;
    let size_gib = size_gib.max(0.25);

    let gpu_node_cfg = json!({
        "runtime": "llamacpp",
        "backend_port": free_port(),
        "slots": [{"name": "slot1", "role": "general", "memory_gib": 4.0, "max_concurrency": 1}],
        "models": {"small": {"source": model_path, "memory_gib": size_gib, "context": 2048}}
    });
    let cpu_node_cfg = json!({
        "runtime": "llamacpp",
        "backend_port": free_port(),
        "slots": [{"name": "slot1", "role": "general", "memory_gib": 4.0, "max_concurrency": 1}],
        "models": {
            "small": {
                "source": model_path,
                "memory_gib": size_gib,
                "context": 2048,
                "preset": {"n-gpu-layers": "0"}
            }
        }
    });

    let token = "local-dist-test-token-12345678";
    let env = [
        ("LOCAILITY_DIST_TEST_TOKEN", token),
        ("LOCAILITY_SKIP_RESERVE_CHECK", "1"),
    ];
    let gpu_node = NodeProc::start(
        "dist-local-gpu",
        gpu_node_cfg,
        &env,
        &["--token-env", "LOCAILITY_DIST_TEST_TOKEN"],
    )
    .await;
    let cpu_node = NodeProc::start(
        "dist-local-cpu",
        cpu_node_cfg,
        &env,
        &["--token-env", "LOCAILITY_DIST_TEST_TOKEN"],
    )
    .await;

    let gw_cfg = json!({
        "runtime": "llamacpp",
        "backend_port": free_port(),
        "nodes": {
            "gpu-node": {"url": gpu_node.base_url, "token_env": "LOCAILITY_DIST_TEST_TOKEN", "timeout_s": 300},
            "cpu-node": {"url": cpu_node.base_url, "token_env": "LOCAILITY_DIST_TEST_TOKEN", "timeout_s": 300}
        },
        "slots": [
            {"name": "gpu", "node": "gpu-node", "role": "general", "memory_gib": 4.0, "max_concurrency": 1},
            {"name": "cpu", "node": "cpu-node", "role": "general", "memory_gib": 4.0, "max_concurrency": 1}
        ],
        "models": {"small": {"source": model_path, "memory_gib": size_gib, "context": 2048, "max_replicas": 2}}
    });
    let gw = GatewayProc::start("dist-local-gw", gw_cfg, &env).await;
    let snap = wait_nodes_state(
        gw.port,
        &[("gpu-node", "healthy"), ("cpu-node", "healthy")],
        Duration::from_secs(15),
    )
    .await;
    check_node_metadata(&snap, "gpu-node", "static", &[], 1.0).unwrap();
    check_node_metadata(&snap, "cpu-node", "static", &[], 1.0).unwrap();

    preload_slot(gw.port, "small", "gpu").await;

    let mut seen = HashSet::new();
    for round in 1..=3 {
        let mut handles = Vec::new();
        for idx in 1..=4 {
            let port = gw.port;
            let body = json!({
                "model": "small",
                "messages": [{"role": "user", "content": format!("Count slowly from 1 to 40 ({round}/{idx}).")}],
                "max_tokens": 120,
                "chat_template_kwargs": {"enable_thinking": false}
            });
            handles.push(tokio::spawn(async move {
                post_json(port, "/v1/chat/completions", &body, &[]).await
            }));
        }
        for h in handles {
            let resp = h.await.unwrap();
            assert_eq!(resp.status, 200, "GGUF request failed: {}", resp.text());
            if let Some(s) = resp.header("x-locaility-slot") {
                seen.insert(s.to_string());
            }
        }
    }
    assert!(
        seen.contains("gpu") && seen.contains("cpu"),
        "expected both gpu and cpu slots to serve live GGUF traffic, saw {seen:?}"
    );
}

#[tokio::test]
async fn distributed_network_multi_host_failover() {
    let raw_nodes = std::env::var("LOCAILITY_TEST_NODES").unwrap_or_default();
    let nodes = parse_test_nodes(&raw_nodes).expect("valid LOCAILITY_TEST_NODES");
    if nodes.len() < 2 {
        eprintln!(
            "SKIP: distributed_network_multi_host_failover: set LOCAILITY_TEST_NODES=\"a=https://host-a:18770,b=https://host-b:18770\" (>=2 nodes) to run live LAN test"
        );
        return;
    }
    let model = std::env::var("LOCAILITY_TEST_MODEL").unwrap_or_else(|_| "small".into());
    let model_source = std::env::var("LOCAILITY_TEST_MODEL_SOURCE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| model.clone());
    let memory_gib = std::env::var("LOCAILITY_TEST_MEMORY_GIB")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(4.0);
    let token_env = Some(
        std::env::var("LOCAILITY_TEST_TOKEN_ENV")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "LOCAILITY_NODE_TOKEN".into()),
    );
    let signing_key_env = std::env::var("LOCAILITY_TEST_SIGNING_KEY_ENV")
        .ok()
        .filter(|s| !s.is_empty());
    let ca_cert = std::env::var("LOCAILITY_TEST_CA_CERT")
        .ok()
        .filter(|s| !s.is_empty());
    let allow_plaintext = std::env::var("LOCAILITY_TEST_ALLOW_PLAINTEXT")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let rounds = std::env::var("LOCAILITY_TEST_ROUNDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(3);
    let concurrency = std::env::var("LOCAILITY_TEST_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(4);
    let max_tokens = std::env::var("LOCAILITY_TEST_MAX_TOKENS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(64);
    let drop_node = std::env::var("LOCAILITY_TEST_DROP_NODE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| nodes[0].name.clone());
    let drop_cmd = std::env::var("LOCAILITY_TEST_DROP_CMD")
        .ok()
        .filter(|s| !s.is_empty());
    let restore_cmd = std::env::var("LOCAILITY_TEST_RESTORE_CMD")
        .ok()
        .filter(|s| !s.is_empty());

    let mut opts = NetworkCoordinatorOpts {
        model: model.clone(),
        model_source,
        memory_gib,
        token_env,
        signing_key_env,
        ca_cert,
        allow_plaintext,
        dead_canary_port: None,
    };
    let backend_port = free_port();
    let cfg = build_network_coordinator_config(backend_port, &nodes, &opts);
    let gw = GatewayProc::start("dist-net-gw", cfg, &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")]).await;

    let targets: Vec<(&str, &str)> = nodes.iter().map(|n| (n.name.as_str(), "healthy")).collect();
    wait_nodes_state(gw.port, &targets, Duration::from_secs(15)).await;
    preload_slot(gw.port, &model, &format!("slot-{}", nodes[0].name)).await;

    let mut seen_nodes = HashSet::new();
    for r in 0..rounds {
        let mut handles = Vec::new();
        for c in 0..concurrency {
            let port = gw.port;
            let body = json!({
                "model": model,
                "messages": [{"role": "user", "content": format!("Count 1..20 ({r}/{c}).")}],
                "max_tokens": max_tokens,
            });
            handles.push(tokio::spawn(async move {
                post_json(port, "/v1/chat/completions", &body, &[]).await
            }));
        }
        for h in handles {
            let resp = h.await.unwrap();
            assert_eq!(resp.status, 200, "network request failed: {}", resp.text());
            if let Some(slot) = resp.header("x-locaility-slot") {
                seen_nodes.insert(slot.strip_prefix("slot-").unwrap_or(slot).to_string());
            }
        }
    }
    assert!(
        seen_nodes.len() >= 2,
        "expected >=2 distinct nodes serving traffic, saw {seen_nodes:?}"
    );

    if let Some(cmd) = drop_cmd.as_deref() {
        run_shell_hook(cmd);
        let post1 = chat_req(gw.port, &model, "post-drop-1", &[]).await;
        assert_eq!(post1.status, 200);
        let sl1 = post1.header("x-locaility-slot").unwrap_or("");
        assert_ne!(sl1.strip_prefix("slot-").unwrap_or(sl1), drop_node);
        wait_nodes_state(gw.port, &[(&drop_node, "down")], Duration::from_secs(10)).await;
        let post2 = chat_req(gw.port, &model, "post-drop-2", &[]).await;
        assert_eq!(post2.status, 200);
        if let Some(rcmd) = restore_cmd.as_deref() {
            run_shell_hook(rcmd);
            wait_nodes_state(gw.port, &[(&drop_node, "healthy")], Duration::from_secs(15)).await;
        }
    } else {
        opts.dead_canary_port = Some(free_port());
        gw.write_config(&build_network_coordinator_config(
            backend_port,
            &nodes,
            &opts,
        ));
        let reload = post_json(gw.port, "/admin/reload", &json!({}), &[]).await;
        assert_eq!(reload.status, 200);
        wait_nodes_state(gw.port, &[("dead-canary", "down")], Duration::from_secs(10)).await;
        let post = chat_req(gw.port, &model, "canary-check", &[]).await;
        assert_eq!(post.status, 200);
        assert_ne!(post.header("x-locaility-slot"), Some("slot-dead-canary"));
    }
}
