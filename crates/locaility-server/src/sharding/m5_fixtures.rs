// crates/locaility-server/src/sharding/m5_fixtures.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-platform fake `SGLang`, `Ray`, and `vLLM` binaries and worker test
//! harness for Milestone 5 experimental multi-node sharding tests.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use serde_json::json;
use tokio::net::TcpListener;

use crate::events::EventBus;
use crate::hardware::GIB;
use crate::kit::test_env::unique_temp_dir;
use crate::node::{node_router, test_state_with_control_opts, NodeState};

const FAKE_SGLANG_SRC: &str = r##"
use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

fn read_http_req(s: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut hend = None;
    loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            hend = Some(pos + 4);
            break;
        }
    }
    let hdr_str = String::from_utf8_lossy(&buf[..hend?]).to_string();
    let mut clen = 0usize;
    for line in hdr_str.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                clen = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let h = hend?;
    while buf.len() < h + clen {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
    }
    let first = hdr_str.lines().next()?;
    let mut parts = first.split_whitespace();
    Some((parts.next()?.to_string(), parts.next()?.to_string()))
}

fn write_json(s: &mut TcpStream, body: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(resp.as_bytes());
    let _ = s.flush();
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("127.0.0.1");
    let mut port: u16 = 0;
    let mut nnodes: usize = 1;
    let mut rank: usize = 0;
    let mut dist_addr = String::new();
    let mut served_name = String::from("sglang-model");
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => { i += 1; host = args[i].clone(); }
            "--port" => { i += 1; port = args[i].parse().unwrap_or(0); }
            "--nnodes" => { i += 1; nnodes = args[i].parse().unwrap_or(1); }
            "--node-rank" => { i += 1; rank = args[i].parse().unwrap_or(0); }
            "--dist-init-addr" => { i += 1; dist_addr = args[i].clone(); }
            "--served-model-name" => { i += 1; served_name = args[i].clone(); }
            _ => {}
        }
        i += 1;
    }

    if rank > 0 {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if let Ok(mut stream) = TcpStream::connect(&dist_addr) {
                let msg = format!("SGLANG_RANK_READY:{rank}\n");
                let _ = stream.write_all(msg.as_bytes());
                let _ = stream.flush();
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        loop {
            thread::sleep(Duration::from_secs(30));
        }
    }

    if nnodes > 1 && !dist_addr.is_empty() {
        let dist_listener = TcpListener::bind(&dist_addr).expect("bind sglang dist_init_addr");
        dist_listener.set_nonblocking(true).unwrap();
        let mut joined = 0usize;
        let deadline = Instant::now() + Duration::from_secs(8);
        while joined < nnodes - 1 && Instant::now() < deadline {
            if let Ok((mut s, _)) = dist_listener.accept() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut b = [0u8; 128];
                if let Ok(n) = s.read(&mut b) {
                    if String::from_utf8_lossy(&b[..n]).contains("SGLANG_RANK_READY:") {
                        joined += 1;
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(25));
            }
        }
        assert_eq!(joined, nnodes - 1, "all remote SGLang ranks must join dist_init_addr");
    }

    let listener = TcpListener::bind((host.as_str(), port)).expect("bind fake sglang http");
    for incoming in listener.incoming() {
        let Ok(mut s) = incoming else { break };
        let Some((_method, path)) = read_http_req(&mut s) else { continue };
        if path.starts_with("/v1/models") || path.starts_with("/models") || path.starts_with("/health") {
            let body = format!(r#"{{"object":"list","data":[{{"id":"{served_name}","status":{{"value":"loaded"}}}}]}}"#);
            write_json(&mut s, &body);
        } else if path.starts_with("/v1/chat/completions") {
            let reply = format!("sglang-exp-ok:nnodes={nnodes}");
            let body = format!(
                r#"{{"id":"chatcmpl-sgl","object":"chat.completion","model":"{served_name}","choices":[{{"index":0,"message":{{"role":"assistant","content":"{reply}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":6,"completion_tokens":4,"total_tokens":10}}}}"#
            );
            write_json(&mut s, &body);
        } else {
            write_json(&mut s, r#"{"status":"ok"}"#);
        }
    }
}
"##;

const FAKE_RAY_SRC: &str = r#"
use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let is_head = args.iter().any(|a| a == "--head");
    let mut port: u16 = 0;
    let mut address = String::new();
    for a in &args {
        if let Some(p) = a.strip_prefix("--port=") {
            port = p.parse().unwrap_or(0);
        } else if let Some(addr) = a.strip_prefix("--address=") {
            address = addr.to_string();
        }
    }
    if is_head {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind fake ray head");
        let workers = Arc::new(AtomicUsize::new(0));
        for incoming in listener.incoming() {
            let Ok(mut s) = incoming else { break };
            let mut b = [0u8; 128];
            let n = s.read(&mut b).unwrap_or(0);
            let msg = String::from_utf8_lossy(&b[..n]);
            if msg.starts_with("RAY_WORKER_JOIN") {
                let c = workers.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = s.write_all(format!("JOINED:{c}").as_bytes());
            } else if msg.starts_with("RAY_STATUS") {
                let c = workers.load(Ordering::SeqCst);
                let _ = s.write_all(format!("WORKERS:{c}").as_bytes());
            }
        }
    } else {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if let Ok(mut s) = TcpStream::connect(&address) {
                let _ = s.write_all(b"RAY_WORKER_JOIN");
                let _ = s.flush();
                let mut b = [0u8; 64];
                let _ = s.read(&mut b);
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        loop {
            thread::sleep(Duration::from_secs(30));
        }
    }
}
"#;

const FAKE_VLLM_SRC: &str = r##"
use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

fn read_http_req(s: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut hend = None;
    loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            hend = Some(pos + 4);
            break;
        }
    }
    let hdr_str = String::from_utf8_lossy(&buf[..hend?]).to_string();
    let first = hdr_str.lines().next()?;
    let mut parts = first.split_whitespace();
    Some((parts.next()?.to_string(), parts.next()?.to_string()))
}

fn write_json(s: &mut TcpStream, body: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(resp.as_bytes());
    let _ = s.flush();
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("127.0.0.1");
    let mut port: u16 = 0;
    let mut backend = String::new();
    let mut pp: usize = 1;
    let mut served_name = String::from("vllm-model");
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => { i += 1; host = args[i].clone(); }
            "--port" => { i += 1; port = args[i].parse().unwrap_or(0); }
            "--distributed-executor-backend" => { i += 1; backend = args[i].clone(); }
            "--pipeline-parallel-size" => { i += 1; pp = args[i].parse().unwrap_or(1); }
            "--served-model-name" => { i += 1; served_name = args[i].clone(); }
            _ => {}
        }
        i += 1;
    }
    assert_eq!(backend, "ray", "vLLM multi-node must pass --distributed-executor-backend ray");
    assert!(pp >= 2, "vLLM multi-node must pass --pipeline-parallel-size >= 2");

    let ray_addr = env::var("RAY_ADDRESS").expect("RAY_ADDRESS env set by coordinator");
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut workers_joined = 0usize;
    while Instant::now() < deadline {
        if let Ok(mut s) = TcpStream::connect(&ray_addr) {
            let _ = s.write_all(b"RAY_STATUS");
            let mut b = [0u8; 64];
            if let Ok(n) = s.read(&mut b) {
                let txt = String::from_utf8_lossy(&b[..n]);
                if let Some(num) = txt.strip_prefix("WORKERS:") {
                    workers_joined = num.trim().parse().unwrap_or(0);
                    if workers_joined >= pp - 1 {
                        break;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    assert!(workers_joined >= pp - 1, "expected Ray worker(s) joined before vLLM serve");

    let listener = TcpListener::bind((host.as_str(), port)).expect("bind fake vllm http");
    for incoming in listener.incoming() {
        let Ok(mut s) = incoming else { break };
        let Some((_method, path)) = read_http_req(&mut s) else { continue };
        if path.starts_with("/v1/models") || path.starts_with("/models") || path.starts_with("/health") {
            let body = format!(r#"{{"object":"list","data":[{{"id":"{served_name}"}}]}}"#);
            write_json(&mut s, &body);
        } else if path.starts_with("/v1/chat/completions") {
            let reply = format!("vllm-ray-ok:pp={pp}:workers={workers_joined}");
            let body = format!(
                r#"{{"id":"chatcmpl-vllm","object":"chat.completion","model":"{served_name}","choices":[{{"index":0,"message":{{"role":"assistant","content":"{reply}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":5,"completion_tokens":4,"total_tokens":9}}}}"#
            );
            write_json(&mut s, &body);
        } else {
            write_json(&mut s, r#"{"status":"ok"}"#);
        }
    }
}
"##;

fn compile_fake(dir: &Path, name: &str, src: &str) -> PathBuf {
    let rs = dir.join(format!("{name}.rs"));
    let bin = if cfg!(windows) {
        dir.join(format!("{name}.exe"))
    } else {
        dir.join(name)
    };
    std::fs::write(&rs, src).unwrap();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let st = Command::new(rustc)
        .arg("--edition=2021")
        .arg(&rs)
        .arg("-o")
        .arg(&bin)
        .status()
        .expect("compile fake binary");
    assert!(st.success(), "failed compiling {name}");
    bin
}

pub(super) fn fake_m5_binaries() -> (PathBuf, PathBuf, PathBuf) {
    static BINS: OnceLock<(PathBuf, PathBuf, PathBuf)> = OnceLock::new();
    BINS.get_or_init(|| {
        let dir = unique_temp_dir("fake-m5-dist-bins");
        let sglang = compile_fake(&dir, "fake-sglang", FAKE_SGLANG_SRC);
        let ray = compile_fake(&dir, "fake-ray", FAKE_RAY_SRC);
        let vllm = compile_fake(&dir, "fake-vllm", FAKE_VLLM_SRC);
        (sglang, ray, vllm)
    })
    .clone()
}

pub(super) fn write_hw_fixture(dir: &Path) -> PathBuf {
    let p = dir.join("hw.json");
    std::fs::write(
        &p,
        serde_json::to_string(&json!({
            "os": "linux",
            "arch": "x86_64",
            "cpu": "Test CPU",
            "cpu_count": 16,
            "ram_total_bytes": 64 * GIB,
            "ram_available_bytes": 48 * GIB,
            "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":16384}],
            "gpu_count": 1,
            "disk_free_bytes": 100 * GIB,
            "profile": "vllm-single"
        }))
        .unwrap(),
    )
    .unwrap();
    p
}

pub(super) async fn spawn_m5_worker(
    state_dir: PathBuf,
    token: &str,
    node_id: &str,
    coord_uuid: &str,
    allow_exp: bool,
    weights_path: Option<&Path>,
) -> (SocketAddr, NodeState, tokio::task::JoinHandle<()>) {
    std::fs::create_dir_all(&state_dir).unwrap();
    let models_val = match weights_path {
        Some(wp) => json!({
            "exp-model": {
                "source": wp.to_string_lossy(),
                "memory_gib": 24.0
            }
        }),
        None => json!({}),
    };
    let worker_cfg = json!({
        "schema_version": 1,
        "runtime": "vllm",
        "node": {
            "allowed_coordinators": [coord_uuid],
            "allow_experimental_distributed": allow_exp
        },
        "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0, "reserved_disk": 10.0 },
        "models": models_val
    });
    std::fs::write(
        state_dir.join("config.json"),
        serde_json::to_string_pretty(&worker_cfg).unwrap(),
    )
    .unwrap();
    let state = test_state_with_control_opts(
        Arc::new(EventBus::new()),
        Some(token),
        Some(node_id),
        state_dir,
        false,
        false,
        true,
    );
    let app = node_router(state.clone(), "127.0.0.1".to_string());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, state, handle)
}
