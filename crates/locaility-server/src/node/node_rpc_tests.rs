// crates/locaility-server/src/node/node_rpc_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box integration tests for `locaility-node` Mode B `/rpc/*` endpoints,
//! coordinator allowlist + LAN-only IP enforcement, sequential multi-connect
//! AEAD tunnel forwarding to a real loopback fake `rpc-server` child process,
//! disk-gated `--cache` + `prune_rpc_cache`, and clean child reaping.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, test_state_with_control_opts, NodeState};
use crate::node_rpc::{prune_rpc_cache, rpc_cache_bytes};
use crate::node_transport::signed_request_headers;
use crate::rpc_tunnel::client::{RpcTunnelForwarder, TunnelClientConfig};
use crate::rpc_tunnel::protocol::HEADER_COORDINATOR_ID;

const FAKE_RPC_RUST_SRC: &str = r#"
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("0.0.0.0");
    let mut port: u16 = 0;
    let mut cache = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-H" | "--host" => {
                i += 1;
                host = args[i].clone();
            }
            "-p" | "--port" => {
                i += 1;
                port = args[i].parse().expect("port");
            }
            "-c" | "--cache" => {
                cache = true;
            }
            _ => {}
        }
        i += 1;
    }
    assert_eq!(host, "127.0.0.1", "rpc-server must strictly bind 127.0.0.1");
    assert!(port > 0, "rpc-server requires non-zero port");
    if let Ok(marker) = env::var("LOCAILITY_FAKE_RPC_ARGS_FILE") {
        let _ = fs::write(
            marker,
            format!("host={host}\nport={port}\ncache={cache}\n"),
        );
    }
    if cache {
        if let Ok(cache_dir) = env::var("LLAMA_CACHE") {
            let p = PathBuf::from(cache_dir);
            let _ = fs::create_dir_all(&p);
            let _ = fs::write(p.join("tensor-0001.rpc"), vec![0xABu8; 4096]);
        }
    }
    let mut listener = None;
    for _ in 0..50 {
        if let Ok(l) = TcpListener::bind((host.as_str(), port)) {
            listener = Some(l);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let listener = listener.expect("bind fake rpc-server");
    let mut conn_num: u64 = 0;
    // Sequential single-client accept loop matching upstream ggml-rpc.cpp:2944-2953.
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else { break };
        conn_num += 1;
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let reply = format!(
                        "RPC_OK:{conn_num}:{}",
                        String::from_utf8_lossy(&buf[..n])
                    );
                    if stream.write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
                Err(_) => break,
            }
        }
    }
}
"#;

fn fake_rpc_server_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = unique_temp_dir("fake-rpc-server-bin");
        let src = dir.join("fake_rpc_server.rs");
        let exe = if cfg!(windows) {
            dir.join("fake-rpc-server.exe")
        } else {
            dir.join("fake-rpc-server")
        };
        std::fs::write(&src, FAKE_RPC_RUST_SRC).expect("write fake_rpc_server.rs");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let status = Command::new(rustc)
            .arg(&src)
            .arg("-O")
            .arg("-o")
            .arg(&exe)
            .status()
            .expect("invoke rustc for fake-rpc-server");
        assert!(status.success(), "rustc failed building fake-rpc-server");
        exe
    })
}

fn signed_coord_headers(
    token: &str,
    coord_id: &str,
    method: &str,
    url: &str,
    body: &[u8],
) -> Vec<(String, String)> {
    let mut h = vec![
        ("authorization".to_string(), format!("Bearer {token}")),
        (HEADER_COORDINATOR_ID.to_string(), coord_id.to_string()),
    ];
    h.extend(signed_request_headers(method, url, body, token));
    h
}

async fn spawn_worker_with_connect_info(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = node_router(state, "127.0.0.1".to_string());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

#[test]
fn rpc_endpoints_enforce_signed_auth_fail_closed_allowlist_lan_ip_and_busy_gate() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        use axum::body::Body;
        use axum::extract::{ConnectInfo, State};
        use axum::http::Request;

        let dir = unique_temp_dir("node-rpc-auth-gates");
        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let hw_path = dir.join("hw.json");
        std::fs::write(
            &hw_path,
            serde_json::to_string(&json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Test CPU",
                "cpu_count": 16,
                "ram_total_bytes": 64 * GIB,
                "ram_available_bytes": 48 * GIB,
                "gpus": [{
                    "vendor": "nvidia",
                    "index": 0,
                    "name": "Test GPU",
                    "vram_total_mib": 16384,
                    "vram_free_mib": 14336,
                    "unified": false
                }],
                "gpu_count": 1,
                "disk_free_bytes": 60 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let _hw_env = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs_env = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu_env = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");

        // 1. Empty allowed_coordinators config -> 403 coordinator_not_allowlisted.
        std::fs::write(dir.join("config.json"), r#"{"schema_version":1}"#).unwrap();
        let state_empty = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some("rpc-secret-tok"),
            Some("worker-a"),
            dir.clone(),
            false,
            false,
            false, // Even with require_signed=false on NodeState, /rpc/* must require HMAC signatures!
        );
        let (base, handle) = spawn_worker_with_connect_info(state_empty).await;
        let start_url = format!("{base}/rpc/start");
        let payload = serde_json::to_vec(&json!({
            "session_id": "00112233445566778899aabbccddeeff",
            "coordinator_id": coord_uuid,
            "model": "qwen-72b",
            "need_vram_gib": 6.0,
            "need_ram_gib": 1.0,
            "device": "gpu"
        }))
        .unwrap();

        // 1a. Unsigned bearer-only request -> 401 unauthorized!
        let unsigned_hdrs = vec![(
            "authorization".to_string(),
            "Bearer rpc-secret-tok".to_string(),
        )];
        let (st_unsigned, _) = http_client::http_json_ca(
            "POST",
            &start_url,
            &unsigned_hdrs,
            payload.clone(),
            5.0,
            None,
        )
        .await
        .unwrap();
        assert_eq!(st_unsigned, 401, "/rpc/start must reject unsigned requests");

        // 1b. Signed request against empty allowlist -> 403 coordinator_not_allowlisted.
        let hdrs = signed_coord_headers("rpc-secret-tok", coord_uuid, "POST", &start_url, &payload);
        let (st_empty, body_empty) =
            http_client::http_json_ca("POST", &start_url, &hdrs, payload.clone(), 5.0, None)
                .await
                .unwrap();
        assert_eq!(
            st_empty, 403,
            "empty allowlist must fail closed: {body_empty}"
        );
        assert_eq!(
            body_empty["error"]["code"],
            json!("coordinator_not_allowlisted")
        );
        handle.abort();

        // 2. Allowlisted coordinator UUID from public internet IP (8.8.8.8) -> 403!
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "node": {
                    "allowed_coordinators": [coord_uuid]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let state_allow = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some("rpc-secret-tok"),
            Some("worker-a"),
            dir.clone(),
            false,
            false,
            true,
        );
        let pub_hdrs = signed_coord_headers(
            "rpc-secret-tok",
            coord_uuid,
            "POST",
            "http://198.51.100.20:18770/rpc/start",
            &payload,
        );
        let mut req_builder = Request::builder()
            .method("POST")
            .uri("/rpc/start")
            .header("host", "198.51.100.20:18770")
            .header("content-type", "application/json");
        for (k, v) in &pub_hdrs {
            req_builder = req_builder.header(k.as_str(), v.as_str());
        }
        let mut pub_req = req_builder.body(Body::from(payload.clone())).unwrap();
        pub_req
            .extensions_mut()
            .insert(ConnectInfo("8.8.8.8:51234".parse::<SocketAddr>().unwrap()));
        let pub_resp = crate::node_rpc::rpc_start(State(state_allow.clone()), pub_req).await;
        assert_eq!(
            pub_resp.status().as_u16(),
            403,
            "public internet peer IP must fail closed even when coordinator UUID matches"
        );

        // 3. Busy worker (CPU load 85%) -> 409 node_busy!
        let _busy_cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "85.0");
        let (base2, handle2) = spawn_worker_with_connect_info(state_allow).await;
        let url2 = format!("{base2}/rpc/start");
        let hdrs2 = signed_coord_headers("rpc-secret-tok", coord_uuid, "POST", &url2, &payload);
        let (st_busy, body_busy) =
            http_client::http_json_ca("POST", &url2, &hdrs2, payload, 5.0, None)
                .await
                .unwrap();
        assert_eq!(st_busy, 409, "busy worker must return 409: {body_busy}");
        assert_eq!(body_busy["error"]["code"], json!("node_busy"));

        handle2.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn end_to_end_fake_rpc_server_binds_loopback_handles_sequential_multi_connect_and_reaps() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let fake_bin = fake_rpc_server_bin();
    let dir = unique_temp_dir("node-rpc-e2e");
    let marker = dir.join("fake-rpc-args.txt");
    let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
    let token_env = "LOCAILITY_TEST_M1_RPC_TOKEN";
    let secret = "m1-aead-rpc-cluster-secret-key";

    let hw_path = dir.join("hw.json");
    std::fs::write(
        &hw_path,
        serde_json::to_string(&json!({
            "os": "linux",
            "arch": "x86_64",
            "cpu": "Test CPU",
            "cpu_count": 16,
            "ram_total_bytes": 64 * GIB,
            "ram_available_bytes": 48 * GIB,
            "gpus": [{
                "vendor": "nvidia",
                "index": 0,
                "name": "Test GPU",
                "vram_total_mib": 16384,
                "vram_free_mib": 14336,
                "unified": false
            }],
            "gpu_count": 1,
            "disk_free_bytes": 60 * GIB,
            "profile": "llamacpp-single"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "resources": {
                "preset": "dedicated",
                "reserved_vram": 2.0,
                "reserved_ram": 4.0,
                "reserved_disk": 10.0
            },
            "node": {
                "allowed_coordinators": [coord_uuid]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let _hw_env = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
    let _procs_env = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
    let _cpu_env = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "8.0");
    let _bin_env = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_bin.to_str().unwrap());
    let _marker_env = EnvGuard::set("LOCAILITY_FAKE_RPC_ARGS_FILE", marker.to_str().unwrap());
    let _tok_env = EnvGuard::set(token_env, secret);

    let state = test_state_with_control_opts(
        Arc::new(EventBus::new()),
        Some(secret),
        Some("worker-a"),
        dir.clone(),
        false,
        false,
        true,
    );
    let (base, handle) = spawn_worker_with_connect_info(state.clone()).await;

    // 1. POST /rpc/start spawns fake rpc-server strictly on 127.0.0.1:<ephemeral> with -c.
    let session_id = "fedcba9876543210fedcba9876543210";
    let start_url = format!("{base}/rpc/start");
    let start_payload = serde_json::to_vec(&json!({
        "session_id": session_id,
        "coordinator_id": coord_uuid,
        "model": "qwen3-72b-q4",
        "need_vram_gib": 8.0,
        "need_ram_gib": 2.0,
        "device": "gpu"
    }))
    .unwrap();
    let start_hdrs = signed_coord_headers(secret, coord_uuid, "POST", &start_url, &start_payload);
    let (st, start_resp) =
        http_client::http_json_ca("POST", &start_url, &start_hdrs, start_payload, 10.0, None)
            .await
            .unwrap();
    assert_eq!(st, 200, "/rpc/start failed: {start_resp}");
    assert_eq!(start_resp["session_id"], json!(session_id));
    assert_eq!(start_resp["node_id"], json!("worker-a"));
    assert_eq!(start_resp["cache_enabled"], json!(true));

    let marker_txt = std::fs::read_to_string(&marker).expect("fake rpc-server marker file");
    assert!(
        marker_txt.contains("host=127.0.0.1") && marker_txt.contains("cache=true"),
        "unexpected fake rpc-server bind args: {marker_txt}"
    );
    assert!(
        rpc_cache_bytes(&dir) >= 4096,
        "expected LLAMA_CACHE tensor cache artifact to be counted"
    );

    // 2. Coordinator starts RpcTunnelForwarder and performs SEQUENTIAL multi-connect
    // (simulating llama-server ggml_backend_rpc_add_server probe followed by tensor compute).
    let fwd = RpcTunnelForwarder::start(
        TunnelClientConfig {
            node_name: "worker-a".to_string(),
            node_url: base.clone(),
            allow_plaintext: false,
            token_env: token_env.to_string(),
            signing_key_env: None,
            expected_node_id: Some("worker-a".to_string()),
            coordinator_id: coord_uuid.to_string(),
            session_id: session_id.to_string(),
            heartbeat_interval: Duration::from_millis(100),
            dead_peer_timeout: Duration::from_secs(2),
        },
        None,
    )
    .await
    .expect("start RpcTunnelForwarder");

    // Connection #1 (device enumeration probe -> closes socket cleanly)
    {
        let mut c1 = TcpStream::connect(fwd.local_addr).await.unwrap();
        c1.write_all(b"GET_ALLOC_MEMORY").await.unwrap();
        c1.flush().await.unwrap();
        let mut buf = [0u8; 128];
        let n = c1.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"RPC_OK:1:GET_ALLOC_MEMORY");
    }

    // GET /rpc/status must succeed without opening any competing TCP connection to rpc_port!
    let status_url = format!("{base}/rpc/status");
    let status_hdrs = signed_coord_headers(secret, coord_uuid, "GET", &status_url, &[]);
    let (st_stat, stat_body) =
        http_client::http_json_ca("GET", &status_url, &status_hdrs, Vec::new(), 5.0, None)
            .await
            .unwrap();
    assert_eq!(st_stat, 200, "/rpc/status failed: {stat_body}");
    assert_eq!(stat_body["active"], json!(true));
    assert_eq!(stat_body["alive"], json!(true));
    assert_eq!(stat_body["session_id"], json!(session_id));

    // Connection #2 (persistent graph compute dispatcher reusing same session_id!)
    {
        let mut c2 = TcpStream::connect(fwd.local_addr).await.unwrap();
        c2.write_all(b"GRAPH_COMPUTE_LAYER_48").await.unwrap();
        c2.flush().await.unwrap();
        let mut buf = [0u8; 128];
        let n = c2.read(&mut buf).await.unwrap();
        assert_eq!(
            &buf[..n],
            b"RPC_OK:2:GRAPH_COMPUTE_LAYER_48",
            "second sequential connection must hit conn_num=2 (proving /rpc/status opened zero TCP probes)"
        );
    }

    assert!(
        fwd.local_endpoint().starts_with("127.0.0.1:"),
        "forwarder must bind loopback"
    );
    assert!(fwd.last_heartbeat_ms.load(Ordering::Relaxed) > 0);
    fwd.stop();

    // 3. Wrong node_id pin on coordinator forwarder must reject upgrade cleanly!
    let bad_fwd = RpcTunnelForwarder::start(
        TunnelClientConfig {
            node_name: "worker-a".to_string(),
            node_url: base.clone(),
            allow_plaintext: false,
            token_env: token_env.to_string(),
            signing_key_env: None,
            expected_node_id: Some("impostor-worker".to_string()),
            coordinator_id: coord_uuid.to_string(),
            session_id: session_id.to_string(),
            heartbeat_interval: Duration::from_millis(100),
            dead_peer_timeout: Duration::from_secs(1),
        },
        None,
    )
    .await
    .unwrap();
    let mut bad_conn = TcpStream::connect(bad_fwd.local_addr).await.unwrap();
    let _ = bad_conn.write_all(b"PROBE").await;
    let mut tmp = [0u8; 32];
    let n_bad = tokio::time::timeout(Duration::from_secs(2), bad_conn.read(&mut tmp))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n_bad, 0, "mismatched worker node_id must close tunnel immediately");
    bad_fwd.stop();

    // 4. POST /rpc/stop stops and reaps the fake rpc-server process cleanly.
    let stop_url = format!("{base}/rpc/stop");
    let stop_payload = serde_json::to_vec(&json!({ "session_id": session_id })).unwrap();
    let stop_hdrs = signed_coord_headers(secret, coord_uuid, "POST", &stop_url, &stop_payload);
    let (st_stop, stop_body) =
        http_client::http_json_ca("POST", &stop_url, &stop_hdrs, stop_payload, 5.0, None)
            .await
            .unwrap();
    assert_eq!(st_stop, 200, "/rpc/stop failed: {stop_body}");
    assert!(!state.rpc.has_active_session().await);

    // 5. Once stopped, prune_rpc_cache reclaims the worker's cached tensor files.
    let (removed_files, reclaimed_bytes) = prune_rpc_cache(&dir).expect("prune_rpc_cache");
    assert_eq!(removed_files, 1);
    assert!(reclaimed_bytes >= 4096);
    assert_eq!(rpc_cache_bytes(&dir), 0);

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
    });
}
