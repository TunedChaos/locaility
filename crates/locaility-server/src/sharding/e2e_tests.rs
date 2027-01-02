// crates/locaility-server/src/sharding/e2e_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-worker fake-binary black-box tests for Milestone 2 Mode B sharded
//! slot orchestration, RAII partial-failure rollback, and `/v1/chat/completions`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::json;
use tokio::net::TcpListener;

use super::orchestrator::{load_sharded_slot, unload_sharded_slot};
use super::tests::mk_node_cfg;
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, test_state_with_control_opts, NodeState};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

const FAKE_RPC_SRC: &str = r#"
use std::env;
use std::io::{Read, Write};
use std::net::TcpListener;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("0.0.0.0");
    let mut port: u16 = 0;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-H" | "--host" => { i += 1; host = args[i].clone(); }
            "-p" | "--port" => { i += 1; port = args[i].parse().unwrap(); }
            _ => {}
        }
        i += 1;
    }
    assert_eq!(host, "127.0.0.1");
    let mut listener = None;
    for _ in 0..50 {
        if let Ok(l) = TcpListener::bind((host.as_str(), port)) {
            listener = Some(l);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let listener = listener.expect("bind fake rpc");
    let mut conn_n: u64 = 0;
    for incoming in listener.incoming() {
        let Ok(mut s) = incoming else { break };
        conn_n += 1;
        let mut buf = [0u8; 2048];
        loop {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let msg = format!("SHARD_ACK:{conn_n}:{}", String::from_utf8_lossy(&buf[..n]));
                    if s.write_all(msg.as_bytes()).is_err() { break; }
                    let _ = s.flush();
                }
            }
        }
    }
}
"#;

const FAKE_LLAMA_SERVER_SRC: &str = r##"
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

fn probe_rpc_workers(rpc_csv: &str) -> Result<Vec<String>, String> {
    let mut acks = Vec::new();
    for ep in rpc_csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        // Connect #1: simulate ggml_backend_rpc_add_server device enumeration
        {
            let mut c1 = TcpStream::connect(ep).map_err(|e| format!("probe {ep}: {e}"))?;
            c1.write_all(b"ENUM_DEV").map_err(|e| e.to_string())?;
            c1.flush().ok();
            let mut b = [0u8; 256];
            let n = c1.read(&mut b).map_err(|e| e.to_string())?;
            if n == 0 { return Err(format!("empty enum reply from {ep}")); }
        }
        // Connect #2: simulate graph compute session over same session_id
        {
            let mut c2 = TcpStream::connect(ep).map_err(|e| format!("compute {ep}: {e}"))?;
            c2.write_all(b"COMPUTE_TENSOR").map_err(|e| e.to_string())?;
            c2.flush().ok();
            let mut b = [0u8; 256];
            let n = c2.read(&mut b).map_err(|e| e.to_string())?;
            if n == 0 { return Err(format!("empty compute reply from {ep}")); }
            acks.push(String::from_utf8_lossy(&b[..n]).to_string());
        }
    }
    Ok(acks)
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
    let mut ts_arg = String::new();
    let mut split_mode = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => { i += 1; host = args[i].clone(); }
            "--port" => { i += 1; port = args[i].parse().unwrap(); }
            "--rpc" => { i += 1; rpc_arg = args[i].clone(); }
            "--tensor-split" => { i += 1; ts_arg = args[i].clone(); }
            "--split-mode" => { i += 1; split_mode = args[i].clone(); }
            _ => {}
        }
        i += 1;
    }
    let no_comm = env::var("GGML_RPC_NO_COMM").unwrap_or_default();
    if let Ok(rec) = env::var("LOCAILITY_FAKE_LLAMA_RECORD") {
        let _ = fs::write(
            rec,
            format!("no_comm={no_comm}\nsplit_mode={split_mode}\nrpc={rpc_arg}\ntensor_split={ts_arg}\n"),
        );
    }
    let state: Arc<Mutex<(Option<String>, Vec<String>)>> = Arc::new(Mutex::new((None, Vec::new())));
    let listener = TcpListener::bind((host.as_str(), port)).expect("bind fake llama-server");
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else { break };
        let Some((method, path, body)) = read_http_req(&mut stream) else { continue };
        if method == "GET" && path.starts_with("/models") {
            let guard = state.lock().unwrap();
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
            match probe_rpc_workers(&rpc_arg) {
                Ok(acks) => {
                    let mut guard = state.lock().unwrap();
                    guard.0 = Some(model_name);
                    guard.1 = acks;
                    write_json(&mut stream, 200, r#"{"success":true}"#);
                }
                Err(e) => {
                    write_json(&mut stream, 500, &format!(r#"{{"error":"{e}"}}"#));
                }
            }
        } else if method == "GET" && path.starts_with("/slots") {
            write_json(&mut stream, 200, r#"[{"id":0,"is_processing":false,"state":0}]"#);
        } else if method == "POST" && path.starts_with("/v1/chat/completions") {
            let guard = state.lock().unwrap();
            let m = guard.0.clone().unwrap_or_else(|| "unknown".to_string());
            let joined = guard.1.join("|");
            let reply = format!(
                r#"{{"id":"chatcmpl-sharded","object":"chat.completion","created":1,"model":"{m}","choices":[{{"index":0,"message":{{"role":"assistant","content":"SHARDED_OK:{ts_arg}:{joined}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":8,"completion_tokens":6,"total_tokens":14}}}}"#
            );
            write_json(&mut stream, 200, &reply);
        } else {
            write_json(&mut stream, 200, r#"{"ok":true}"#);
        }
    }
}
"##;

pub(super) fn fake_binaries() -> &'static (PathBuf, PathBuf) {
    static BINS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    BINS.get_or_init(|| {
        let dir = unique_temp_dir("m2-fake-sharding-bins");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let rpc_src = dir.join("fake_rpc.rs");
        let llama_src = dir.join("fake_llama.rs");
        let (rpc_exe, llama_exe) = if cfg!(windows) {
            (dir.join("fake-rpc.exe"), dir.join("fake-llama.exe"))
        } else {
            (dir.join("fake-rpc"), dir.join("fake-llama"))
        };
        std::fs::write(&rpc_src, FAKE_RPC_SRC).unwrap();
        std::fs::write(&llama_src, FAKE_LLAMA_SERVER_SRC).unwrap();
        assert!(Command::new(&rustc)
            .args([
                rpc_src.to_str().unwrap(),
                "-O",
                "-o",
                rpc_exe.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success());
        assert!(Command::new(&rustc)
            .args([
                llama_src.to_str().unwrap(),
                "-O",
                "-o",
                llama_exe.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success());
        (rpc_exe, llama_exe)
    })
}

pub(super) async fn spawn_worker(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = node_router(state, "127.0.0.1".to_string());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

#[test]
fn orchestrator_rolls_back_started_workers_on_partial_busy_or_https_error() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, fake_llama) = fake_binaries();
        let dir = unique_temp_dir("m2-raii-rollback");
        let dir_a = dir.join("worker-a");
        let dir_b = dir.join("worker-b");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M2_ROLLBACK_TOK";
        let secret = "m2-rollback-cluster-secret";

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
            "node": { "allowed_coordinators": [coord_uuid] }
        }))
        .unwrap();
        std::fs::write(dir_a.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(dir_b.join("config.json"), &worker_cfg).unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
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
            dir_b,
            false,
            false,
            true,
        );
        // Hold download_gate on worker-b so worker-b rejects /rpc/start with 409 node_busy!
        let _busy_b = state_b.download_gate.lock().await;

        let (url_a, h_a) = spawn_worker(state_a.clone()).await;
        let (url_b, h_b) = spawn_worker(state_b.clone()).await;

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            server_bin: Some(fake_llama.to_string_lossy().to_string()),
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());
        cfg.nodes.insert(
            "worker-a".into(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        cfg.nodes.insert(
            "worker-b".into(),
            mk_node_cfg(&url_b, tok_env, Some("worker-b")),
        );
        let slot = SlotConfig {
            name: "cluster-sharded".into(),
            memory_gib: 32.0,
            shard_nodes: vec!["local".into(), "worker-a".into(), "worker-b".into()],
            ..SlotConfig::default()
        };
        let model = ModelSpec {
            source: Some("org/Giant-GGUF:Q4_K_M".into()),
            memory_gib: 18.0,
            ..ModelSpec::default()
        };

        // 1. Partial failure on worker-b must stop worker-a's started rpc-server via RAII rollback!
        let err = load_sharded_slot(
            &cfg,
            &dir_coord,
            None,
            "giant-28b",
            &model,
            "cluster-sharded",
            &slot,
        )
        .await
        .expect_err("busy worker-b must abort sharded load");
        assert!(
            err.to_string().contains("worker-b") || err.to_string().contains("node_busy"),
            "unexpected error: {err}"
        );
        assert!(
            !state_a.rpc.has_active_session().await,
            "RAII rollback must stop worker-a rpc-server when worker-b rejects /rpc/start"
        );

        // 2. https:// URL on a shard worker fails fast with actionable message!
        cfg.nodes.get_mut("worker-a").unwrap().url = "https://gpu-a.example.com:18770".into();
        let https_err = load_sharded_slot(
            &cfg,
            &dir_coord,
            None,
            "giant-28b",
            &model,
            "cluster-sharded",
            &slot,
        )
        .await
        .expect_err("https shard URL must fail fast");
        assert!(https_err.to_string().contains("ChaCha20-Poly1305"));

        h_a.abort();
        h_b.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn black_box_sharded_chat_completion_serves_over_two_rpc_tunnels_and_tears_down_cleanly() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, fake_llama) = fake_binaries();
        let dir = unique_temp_dir("m2-e2e-sharded-chat");
        let dir_a = dir.join("worker-a");
        let dir_b = dir.join("worker-b");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M2_E2E_TOK";
        let secret = "m2-e2e-sharded-secret-key";
        let rec_file = dir.join("llama-argv-record.txt");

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
        let _rec = EnvGuard::set("LOCAILITY_FAKE_LLAMA_RECORD", rec_file.to_str().unwrap());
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
            dir_b,
            false,
            false,
            true,
        );
        let (url_a, h_a) = spawn_worker(state_a.clone()).await;
        let (url_b, h_b) = spawn_worker(state_b.clone()).await;

        let fake_gguf = dir.join("giant-30b.gguf");
        std::fs::write(&fake_gguf, b"FAKE").unwrap();

        let gw_port_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_backend_port = gw_port_probe.local_addr().unwrap().port();
        drop(gw_port_probe);
        // Simulate macOS sequential ephemeral port allocation occupying backend_port+1..=backend_port+7.
        let mut _occupied_window = Vec::new();
        for off in 1..=7u16 {
            if let Ok(l) =
                std::net::TcpListener::bind(("127.0.0.1", base_backend_port.saturating_add(off)))
            {
                _occupied_window.push(l);
            }
        }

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
            "worker-a".to_string(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        nodes.insert(
            "worker-b".to_string(),
            mk_node_cfg(&url_b, tok_env, Some("worker-b")),
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: base_backend_port,
            server_bin: Some(fake_llama.to_string_lossy().to_string()),
            slots: vec![
                SlotConfig {
                    name: "local-gpu".to_string(),
                    memory_gib: 12.0,
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "cluster-sharded".to_string(),
                    memory_gib: 36.0,
                    shard_nodes: vec![
                        "local".to_string(),
                        "worker-a".to_string(),
                        "worker-b".to_string(),
                    ],
                    ..SlotConfig::default()
                },
            ],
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
        let gw_app = crate::router(app_state);
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        // 1. Send POST /v1/chat/completions for 24 GiB giant-30b (too large for 12 GiB local-gpu,
        // automatically placed onto cluster-sharded across local + worker-a + worker-b!).
        let chat_body = json!({
            "model": "giant-30b",
            "messages": [{"role": "user", "content": "Hello across 3 nodes!"}]
        });
        let (st, resp) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &chat_body,
            30.0,
        )
        .await
        .expect("POST /v1/chat/completions");
        assert_eq!(st, 200, "sharded chat completion failed: {resp}");
        let content = resp["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("");
        assert!(
            content.contains("SHARDED_OK:") && content.contains("SHARD_ACK:2:COMPUTE_TENSOR"),
            "expected encrypted multi-worker RPC tunnel acknowledgments in completion: {content}"
        );

        let rec_txt = std::fs::read_to_string(&rec_file).expect("fake llama-server record");
        assert!(
            rec_txt.contains("no_comm=1"),
            "GGML_RPC_NO_COMM=1 missing: {rec_txt}"
        );
        assert!(
            rec_txt.contains("split_mode=layer"),
            "--split-mode layer missing: {rec_txt}"
        );
        assert!(state_a.rpc.has_active_session().await);
        assert!(state_b.rpc.has_active_session().await);

        // 2. Inspect GET /admin/slots to verify sharded metadata & ShardPlan!
        let (st_slots, slots_body) =
            http_client::get_json(&format!("{gw_base}/admin/slots"), &[], 5.0)
                .await
                .unwrap();
        assert_eq!(st_slots, 200);
        let sharded_entry = slots_body["slots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == json!("cluster-sharded"))
            .expect("cluster-sharded in /admin/slots");
        assert_eq!(sharded_entry["sharded"], json!(true));
        assert_eq!(
            sharded_entry["shard_plan"]["slices"]
                .as_array()
                .map(Vec::len),
            Some(3)
        );

        // 3. Unload cluster-sharded -> stops local llama-server, tunnels, and both remote rpc-servers!
        let (st_un, un_body) = http_client::post_json(
            &format!("{gw_base}/admin/unload"),
            &[],
            &json!({"slot": "cluster-sharded"}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_un, 200, "/admin/unload failed: {un_body}");
        assert!(
            !state_a.rpc.has_active_session().await,
            "worker-a rpc-server must stop on unload"
        );
        assert!(
            !state_b.rpc.has_active_session().await,
            "worker-b rpc-server must stop on unload"
        );

        let cfg_snap = sched.inner.cfg.read().unwrap().clone();
        unload_sharded_slot(&cfg_snap, &dir_coord, "cluster-sharded").await;

        gw_handle.abort();
        h_a.abort();
        h_b.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
