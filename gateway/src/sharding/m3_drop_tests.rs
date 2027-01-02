// gateway/src/sharding/m3_drop_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 TDD suite (Part 2): `< 1s` dead-peer tunnel & `llama-server`
//! teardown, HTTP `503` / OpenAI SSE `shard_node_unavailable`, single-retry
//! `pools.<name>` fallback, and lazy recovery on worker return.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::e2e_tests::{fake_binaries, spawn_worker};
use super::tests::mk_node_cfg;
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::test_state_with_control_opts;
use crate::pools::{PoolConfig, PoolStrategy};
use crate::scheduler::Scheduler;
use crate::state::{build_backend_client, AppState};
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

const BLOCKING_LLAMA_SERVER_SRC: &str = r##"
use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

fn probe_rpc_workers(rpc_csv: &str) -> Result<Vec<String>, String> {
    let mut eps = Vec::new();
    for ep in rpc_csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut c1 = TcpStream::connect(ep).map_err(|e| format!("probe {ep}: {e}"))?;
        c1.write_all(b"ENUM_DEV").map_err(|e| e.to_string())?;
        c1.flush().ok();
        let mut b = [0u8; 256];
        let n = c1.read(&mut b).map_err(|e| e.to_string())?;
        if n == 0 { return Err(format!("empty enum reply from {ep}")); }
        eps.push(ep.to_string());
    }
    Ok(eps)
}

fn read_http_req(s: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            break;
        }
    }
    let hend = header_end?;
    let hdr_str = String::from_utf8_lossy(&buf[..hend]).to_string();
    let mut content_len = 0usize;
    for line in hdr_str.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    while buf.len() < hend + content_len {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
    }
    let first = hdr_str.lines().next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let body = String::from_utf8_lossy(&buf[hend..hend.saturating_add(content_len).min(buf.len())]).to_string();
    Some((method, path, body))
}

fn write_json(s: &mut TcpStream, code: u16, body: &str) {
    let status_text = if code == 200 { "OK" } else { "Internal Server Error" };
    let resp = format!(
        "HTTP/1.1 {code} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(resp.as_bytes());
    let _ = s.flush();
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("127.0.0.1");
    let mut port: u16 = 0;
    let mut rpc_arg = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => { i += 1; host = args[i].clone(); }
            "--port" => { i += 1; port = args[i].parse().unwrap(); }
            "--rpc" => { i += 1; rpc_arg = args[i].clone(); }
            _ => {}
        }
        i += 1;
    }
    let block_on_chat = env::var("LOCAILITY_FAKE_LLAMA_HOLD_RPC").as_deref() == Ok("1");
    let state: Arc<Mutex<(Option<String>, Vec<String>)>> = Arc::new(Mutex::new((None, Vec::new())));
    let mut listener = None;
    for _ in 0..50 {
        if let Ok(l) = TcpListener::bind((host.as_str(), port)) {
            listener = Some(l);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let listener = listener.expect("bind blocking fake llama");
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else { break };
        let st_clone = Arc::clone(&state);
        let rpc_clone = rpc_arg.clone();
        std::thread::spawn(move || {
            let Some((method, path, body)) = read_http_req(&mut stream) else { return };
            if method == "GET" && path.starts_with("/models") {
                let guard = st_clone.lock().unwrap();
                let data = match &guard.0 {
                    Some(m) => format!(r#"[{{"id":"{m}","status":{{"value":"loaded"}}}}]"#),
                    None => "[]".to_string(),
                };
                write_json(&mut stream, 200, &format!(r#"{{"data":{data}}}"#));
            } else if method == "POST" && path == "/models/load" {
                let model_name = body
                    .split("\"model\"")
                    .nth(1)
                    .and_then(|s| s.split('"').nth(1))
                    .unwrap_or("sharded-model")
                    .to_string();
                match probe_rpc_workers(&rpc_clone) {
                    Ok(eps) => {
                        let mut guard = st_clone.lock().unwrap();
                        guard.0 = Some(model_name);
                        guard.1 = eps;
                        write_json(&mut stream, 200, r#"{"success":true}"#);
                    }
                    Err(e) => write_json(&mut stream, 500, &format!(r#"{{"error":"{e}"}}"#)),
                }
            } else if method == "POST" && path.starts_with("/v1/chat/completions") {
                let is_stream = body.contains("\"stream\":true") || body.contains("\"stream\": true");
                let eps = st_clone.lock().unwrap().1.clone();
                if block_on_chat && body.contains("TRIGGER_DROP_HOLD") {
                    let mut active_rpcs: Vec<TcpStream> = eps
                        .iter()
                        .filter_map(|ep| TcpStream::connect(ep).ok())
                        .collect();
                    for s in &mut active_rpcs {
                        let _ = s.write_all(b"HOLD_COMPUTE");
                        let _ = s.flush();
                    }
                    if is_stream {
                        let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                        let chunk = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n";
                        let framed = format!("{:X}\r\n{}\r\n", chunk.len(), chunk);
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(framed.as_bytes());
                        let _ = stream.flush();
                    }
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    return;
                }
                let m = st_clone.lock().unwrap().0.clone().unwrap_or_else(|| "m".into());
                let reply = format!(
                    r#"{{"id":"chatcmpl-ok","object":"chat.completion","created":1,"model":"{m}","choices":[{{"index":0,"message":{{"role":"assistant","content":"RECOVERED_OR_FALLBACK_OK:{m}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":4,"completion_tokens":4,"total_tokens":8}}}}"#
                );
                write_json(&mut stream, 200, &reply);
            } else {
                write_json(&mut stream, 200, r#"{"ok":true}"#);
            }
        });
    }
}
"##;

fn blocking_llama_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = unique_temp_dir("m3-blocking-llama-bin");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let src = dir.join("blocking_llama.rs");
        let exe = if cfg!(windows) {
            dir.join("blocking-llama.exe")
        } else {
            dir.join("blocking-llama")
        };
        std::fs::write(&src, BLOCKING_LLAMA_SERVER_SRC).unwrap();
        assert!(Command::new(&rustc)
            .args([src.to_str().unwrap(), "-O", "-o", exe.to_str().unwrap()])
            .status()
            .unwrap()
            .success());
        exe
    })
}

async fn post_raw_text(url: &str, body: &Value, timeout_s: f64) -> Result<(u16, String), String> {
    let payload = Bytes::from(serde_json::to_vec(body).unwrap());
    let req = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(payload))
        .map_err(|e| e.to_string())?;
    let client = build_backend_client();
    let dur = Duration::from_secs_f64(timeout_s);
    let resp = tokio::time::timeout(dur, client.request(req))
        .await
        .map_err(|_| "request timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let code = resp.status().as_u16();
    let bytes = tokio::time::timeout(dur, resp.into_body().collect())
        .await
        .map_err(|_| "body collect timed out".to_string())?
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok((code, String::from_utf8_lossy(&bytes).to_string()))
}

#[test]
fn mid_request_and_mid_stream_worker_drop_kills_llama_server_under_1s_and_returns_shard_node_unavailable(
) {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, _) = fake_binaries();
        let blocking_llama = blocking_llama_bin();
        let dir = unique_temp_dir("m3-fast-drop");
        let dir_a = dir.join("worker-a");
        let dir_b = dir.join("worker-b");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M3_DROP_TOK";
        let secret = "m3-fast-drop-secret-key";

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
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":14336,"unified":false}],
                "gpu_count": 1,
                "disk_free_bytes": 60 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let worker_cfg = serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0 },
            "node": { "allowed_coordinators": [coord_uuid] }
        }))
        .unwrap();
        std::fs::write(dir_a.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(dir_b.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(
            dir_coord.join("config.json"),
            r#"{"schema_version":1,"resources":{"preset":"dedicated","reserved_vram":2.0,"reserved_ram":4.0}}"#,
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
        let _hold = EnvGuard::set("LOCAILITY_FAKE_LLAMA_HOLD_RPC", "1");
        let _hb_ms = EnvGuard::set("LOCAILITY_RPC_HEARTBEAT_MS", "80");
        let _dead_ms = EnvGuard::set("LOCAILITY_RPC_DEAD_PEER_MS", "240");
        let _force_heavy = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _tok = EnvGuard::set(tok_env, secret);

        let state_a = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a,
            false,
            false,
            true,
        );
        let state_b = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-b"),
            dir_b.clone(),
            false,
            false,
            true,
        );
        let (url_a, h_a) = spawn_worker(state_a.clone()).await;
        let (url_b, h_b) = spawn_worker(state_b.clone()).await;

        let fake_gguf = dir.join("giant-30b.gguf");
        std::fs::write(&fake_gguf, b"FAKE").unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "giant-30b".to_string(),
            ModelSpec {
                source: Some(fake_gguf.to_string_lossy().to_string()),
                memory_gib: 24.0,
                execution_mode: ExecutionMode::Gpu,
                ..ModelSpec::default()
            },
        );
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".into(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        nodes.insert(
            "worker-b".into(),
            mk_node_cfg(&url_b, tok_env, Some("worker-b")),
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: 39100,
            server_bin: Some(blocking_llama.to_string_lossy().to_string()),
            slots: vec![SlotConfig {
                name: "cluster-sharded".to_string(),
                memory_gib: 36.0,
                shard_nodes: vec!["local".into(), "worker-a".into(), "worker-b".into()],
                ..SlotConfig::default()
            }],
            models,
            nodes,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        let cfg_arc = Arc::new(RwLock::new(cfg));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: dir_coord.clone(),
        };
        let sched = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&dir_coord).unwrap());
        let holds =
            TaskHolds::new(&dir_coord.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, sched.clone(), controller, usage, holds, None);

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        let gw_app = crate::router(app_state.clone());
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        let (st_warm, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-30b", "messages": [{"role": "user", "content": "warmup"}]}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_warm, 200);

        let state_b_drop = state_b.clone();
        let drop_trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            h_b.abort();
            state_b_drop.rpc.stop_all().await;
        });
        let t0 = Instant::now();
        let (st_drop, drop_body) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-30b", "messages": [{"role": "user", "content": "TRIGGER_DROP_HOLD"}]}),
            5.0,
        )
        .await
        .expect("non-stream drop response");
        let elapsed = t0.elapsed();
        let _ = drop_trigger.await;
        assert!(
            elapsed < Duration::from_millis(1200),
            "mid-request shard drop hung for {elapsed:?} (expected < 1s fast kill)"
        );
        assert_eq!(
            st_drop, 503,
            "expected 503 shard_node_unavailable, got {st_drop}: {drop_body}"
        );
        assert_eq!(drop_body["error"]["code"], json!("shard_node_unavailable"));
        assert!(
            drop_body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("worker-b"),
            "error must name dropped worker-b: {drop_body}"
        );
        let mut stopped = false;
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if !state_a.rpc.has_active_session().await {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "surviving worker-a rpc-server must be stopped on sibling shard drop");

        // Part B: Bring fresh worker-b up, reload, and drop mid-stream (`stream: true`)!
        let state_b2 = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-b"),
            dir_b,
            false,
            false,
            true,
        );
        let (url_b2, h_b2) = spawn_worker(state_b2.clone()).await;
        app_state
            .config
            .write()
            .unwrap()
            .nodes
            .get_mut("worker-b")
            .unwrap()
            .url = url_b2;
        app_state.node_health.record_probe_ok("worker-b");
        sched.mark_node_up("worker-b");

        let (st_rewarm, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-30b", "messages": [{"role": "user", "content": "rewarm"}]}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_rewarm, 200);

        let state_b2_drop = state_b2.clone();
        let stream_drop = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            h_b2.abort();
            state_b2_drop.rpc.stop_all().await;
        });
        let t_stream = Instant::now();
        let (st_sse, sse_txt) = post_raw_text(
            &format!("{gw_base}/v1/chat/completions"),
            &json!({
                "model": "giant-30b",
                "stream": true,
                "messages": [{"role": "user", "content": "TRIGGER_DROP_HOLD"}]
            }),
            5.0,
        )
        .await
        .expect("streaming drop response");
        let sse_elapsed = t_stream.elapsed();
        let _ = stream_drop.await;
        assert_eq!(st_sse, 200);
        assert!(sse_elapsed < Duration::from_millis(1500), "mid-stream shard drop hung: {sse_elapsed:?}");
        assert!(
            sse_txt.contains("shard_node_unavailable") && sse_txt.contains("worker-b"),
            "expected OpenAI SSE shard_node_unavailable naming worker-b: {sse_txt}"
        );

        gw_handle.abort();
        h_a.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn virtual_pool_fails_over_once_from_dropped_sharded_member_to_single_node_member_and_recovers() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, _) = fake_binaries();
        let blocking_llama = blocking_llama_bin();
        let dir = unique_temp_dir("m3-pool-failover");
        let dir_a = dir.join("worker-a");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M3_POOL_TOK";
        let secret = "m3-pool-failover-secret";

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
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":14336,"unified":false}],
                "gpu_count": 1,
                "disk_free_bytes": 60 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let worker_cfg = serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0 },
            "node": { "allowed_coordinators": [coord_uuid] }
        }))
        .unwrap();
        std::fs::write(dir_a.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(
            dir_coord.join("config.json"),
            r#"{"schema_version":1,"resources":{"preset":"dedicated","reserved_vram":2.0,"reserved_ram":4.0}}"#,
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
        let _hold = EnvGuard::set("LOCAILITY_FAKE_LLAMA_HOLD_RPC", "1");
        let _hb_ms = EnvGuard::set("LOCAILITY_RPC_HEARTBEAT_MS", "80");
        let _dead_ms = EnvGuard::set("LOCAILITY_RPC_DEAD_PEER_MS", "240");
        let _force_heavy = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _tok = EnvGuard::set(tok_env, secret);

        let fb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fb_port = fb_listener.local_addr().unwrap().port();
        let fb_handle = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/v1/chat/completions",
                axum::routing::post(|| async {
                    axum::Json(json!({
                        "id": "chatcmpl-fb",
                        "object": "chat.completion",
                        "created": 1,
                        "model": "local-8b",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "POOL_FALLBACK_LOCAL_8B"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 3, "total_tokens": 6}
                    }))
                }),
            );
            let _ = axum::serve(fb_listener, app).await;
        });

        let state_a = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a.clone(),
            false,
            false,
            true,
        );
        let (url_a, h_a) = spawn_worker(state_a.clone()).await;

        let fake_gguf = dir.join("giant-22b.gguf");
        std::fs::write(&fake_gguf, b"FAKE").unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "giant-22b".to_string(),
            ModelSpec {
                source: Some(fake_gguf.to_string_lossy().to_string()),
                memory_gib: 20.0,
                execution_mode: ExecutionMode::Gpu,
                ..ModelSpec::default()
            },
        );
        models.insert(
            "local-8b".to_string(),
            ModelSpec {
                url: Some(format!("http://127.0.0.1:{fb_port}")),
                memory_gib: 8.0,
                ..ModelSpec::default()
            },
        );
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".into(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        let mut pools = BTreeMap::new();
        pools.insert(
            "pool:code".into(),
            PoolConfig {
                models: vec!["giant-22b".into(), "local-8b".into()],
                strategy: PoolStrategy::QualityFirst,
                overflow_wait_ms: 60_000,
                advertise_in_models: true,
            },
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: 39200,
            server_bin: Some(blocking_llama.to_string_lossy().to_string()),
            slots: vec![
                SlotConfig {
                    name: "local-gpu".into(),
                    memory_gib: 12.0,
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "cluster-sharded".into(),
                    memory_gib: 24.0,
                    shard_nodes: vec!["local".into(), "worker-a".into()],
                    ..SlotConfig::default()
                },
            ],
            models,
            nodes,
            pools,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        let cfg_arc = Arc::new(RwLock::new(cfg));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: dir_coord.clone(),
        };
        let sched = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&dir_coord).unwrap());
        let holds =
            TaskHolds::new(&dir_coord.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, sched.clone(), controller, usage, holds, None);

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        let gw_app = crate::router(app_state.clone());
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        let (st_w, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-22b", "messages": [{"role": "user", "content": "warm"}]}),
            15.0,
        ).await.unwrap();
        assert_eq!(st_w, 200);

        let state_a_drop = state_a.clone();
        let drop_trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            h_a.abort();
            state_a_drop.rpc.stop_all().await;
        });
        let (st_fb, fb_val, fb_hdrs) = http_client::http_json_bytes_with_headers(
            "POST",
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            serde_json::to_vec(&json!({
                "model": "pool:code",
                "messages": [{"role": "user", "content": "TRIGGER_DROP_HOLD"}]
            }))
            .unwrap(),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st_fb, 200, "pool failover should succeed: {fb_val}");
        assert_eq!(fb_val["choices"][0]["message"]["content"], json!("POOL_FALLBACK_LOCAL_8B"));
        assert!(
            fb_hdrs
                .get("x-locaility-failover")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("cluster-sharded->local-gpu")),
            "expected X-LOCAILITY-Failover header: {fb_hdrs:?}"
        );
        let _ = drop_trigger.await;
        let mut stopped = false;
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if !state_a.rpc.has_active_session().await {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "surviving worker-a rpc-server must be stopped before restart");

        let state_a2 = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a,
            false,
            false,
            true,
        );
        let (url_a2, h_a2) = spawn_worker(state_a2).await;
        app_state.config.write().unwrap().nodes.get_mut("worker-a").unwrap().url = url_a2;
        app_state.node_health.record_probe_ok("worker-a");
        sched.mark_node_up("worker-a");

        let (st_rec, rec_val) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-22b", "messages": [{"role": "user", "content": "recover"}]}),
            15.0,
        ).await.unwrap();
        assert_eq!(st_rec, 200, "lazy reload after recovery failed: {rec_val}");

        gw_handle.abort();
        fb_handle.abort();
        h_a2.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
