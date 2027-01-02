// crates/locaility-server/src/runtime/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::proc::parse_tasklist_csv_alive;

#[test]
fn matching_row_is_alive() {
    let out = "\"llama-server.exe\",\"1234\",\"Console\",\"1\",\"100,000 K\"\r\n";
    assert!(parse_tasklist_csv_alive(out, 1234));
    assert!(!parse_tasklist_csv_alive(out, 9999));
}

#[test]
fn info_no_tasks_is_not_alive() {
    let out = "INFO: No tasks are running which match the specified criteria.\r\n";
    assert!(!parse_tasklist_csv_alive(out, 1234));
}

#[test]
fn blank_output_is_not_alive() {
    assert!(!parse_tasklist_csv_alive("", 1234));
    assert!(!parse_tasklist_csv_alive("\r\n", 1234));
}

/// A tracked child must be reaped when stopped: without tracking, the
/// zombie keeps answering kill(pid, 0) and stop_pid() waits out its full
/// 60s+10s timeout before giving up.
#[cfg(unix)]
#[test]
fn stop_pid_reaps_tracked_child_quickly() {
    use super::{pid_alive, stop_pid, track_child};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleep 30");
    let pid = child.id() as i64;
    track_child(child);
    let start = Instant::now();
    stop_pid(pid);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "stop_pid took {elapsed:?}; zombie child was not reaped"
    );
    assert!(!pid_alive(pid), "child still reported alive after stop_pid");
}

/// Issue #60: effective_load_memory_gib prefers memory_gib over size_gib and
/// returns None (a 0 GiB need) when neither is a positive finite number.
#[test]
fn effective_load_memory_prefers_memory_gib() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 12.0,
        size_gib: Some(7.5),
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), Some(12.0));
}

#[test]
fn effective_load_memory_falls_back_to_size_gib() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 0.0,
        size_gib: Some(7.5),
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), Some(7.5));
}

#[test]
fn effective_load_memory_returns_none_when_unset() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 0.0,
        size_gib: None,
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), None);
}

#[test]
fn disk_offload_preset_enables_mmap_and_strips_conflicting_flags() {
    use std::collections::BTreeMap;

    use serde_json::json;

    use crate::config::{Config, ModelSpec};

    let mut cfg = Config::default();
    cfg.models.insert(
        "huge-moe".into(),
        ModelSpec {
            source: Some("org/Huge-MoE-GGUF:Q4_K_M".into()),
            allow_disk_offload: true,
            preset: BTreeMap::from([
                ("no-mmap".into(), json!(true)),
                ("mlock".into(), json!(true)),
                ("mmap".into(), json!(false)),
                ("n-gpu-layers".into(), json!(24)),
            ]),
            ..Default::default()
        },
    );
    cfg.models.insert(
        "ollama-ext".into(),
        ModelSpec {
            url: Some("http://127.0.0.1:11434".into()),
            api_model: Some("qwen2.5-coder:32b".into()),
            ..Default::default()
        },
    );
    let ini = super::render_models_ini(&cfg);
    assert!(ini.contains("[huge-moe]"), "missing offload section: {ini}");
    assert!(
        !ini.contains("\nmmap ="),
        "must not emit unrecognized mmap key into models.ini: {ini}"
    );
    assert!(!ini.contains("no-mmap"), "no-mmap must be stripped: {ini}");
    assert!(!ini.contains("mlock"), "mlock must be stripped: {ini}");
    assert!(
        !ini.contains("[ollama-ext]"),
        "external URL models must be omitted from models.ini: {ini}"
    );
    assert!(
        super::is_downloaded(cfg.models.get("ollama-ext").unwrap()),
        "external URL models should report ready without local weight download"
    );
    let cpu_ini = super::render_slot_models_ini(&cfg, "huge-moe");
    assert!(!cpu_ini.contains("\nmmap ="));
    assert!(!cpu_ini.contains("no-mmap"));
    assert!(super::render_slot_models_ini(&cfg, "ollama-ext").is_empty());
}

/// Adoption: an untracked llama-server on the backend port is recorded in
/// server.json instead of failing with "port is in use".
#[cfg(target_os = "linux")]
#[tokio::test]
async fn adopts_untracked_router_on_backend_port() {
    use std::process::{Command, Stdio};
    let dir = std::env::temp_dir().join(format!("locaility-adopt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("llama-server");
    std::fs::copy("/usr/bin/python3", &bin)
        .or_else(|_| std::fs::copy("/usr/bin/python", &bin))
        .expect("python");
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let script = "import http.server,sys,os\nif os.fork(): os._exit(0)\nos.setsid()\nclass H(http.server.BaseHTTPRequestHandler):\n    def do_GET(self):\n        self.send_response(200); self.send_header('Content-Type','application/json'); self.end_headers(); self.wfile.write(b'{\"data\":[]}')\n    def log_message(self,*a): pass\nhttp.server.HTTPServer(('127.0.0.1',int(sys.argv[2])),H).serve_forever()";
    use std::os::unix::process::CommandExt;
    // Run through a shell that exits, so the fake router is reparented and
    // does not linger as a zombie child of this test process.
    // Other test threads may fork while the copied binary is still open for
    // writing, which makes exec fail with ETXTBSY; retry briefly.
    let mut child = None;
    for _ in 0..50 {
        match Command::new(&bin)
            .process_group(0)
            .arg("-c")
            .arg(script)
            .arg(dir.to_string_lossy().to_string())
            .arg(port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => {
                child = Some(c);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => panic!("spawn fake router: {e}"),
        }
    }
    let mut child = child.expect("spawn fake router");
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // Point server_bin at the fake router so the start path does not need a
    // real llama-server on PATH (CI runners have none).
    let cfg = crate::config::Config::from_value(&serde_json::json!({
        "runtime": "llamacpp", "backend_port": port, "host": "127.0.0.1",
        "server_bin": bin.to_string_lossy()
    }))
    .unwrap();
    let rt = super::NativeRuntime::new(cfg, dir.clone());
    assert!(!dir.join("server.json").exists());
    let up = rt.up().await;
    let recorded = std::fs::read_to_string(dir.join("server.json")).unwrap_or_default();
    rt.down();
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let still_alive = std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    std::fs::remove_dir_all(&dir).ok();
    assert!(up.is_ok(), "up failed: {up:?}");
    assert!(recorded.contains("\"adopted\": true"), "{recorded}");
    assert!(recorded.contains("\"pid\":"));
    assert!(!still_alive, "down should stop the adopted router");
}

#[test]
fn load_already_loaded_llamacpp_model_skips_reserve_gate() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::routing::{get, post};
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-already-loaded-reserve");
    let hw = dir.join("hw.json");
    std::fs::write(
        &hw,
        r#"{"profile": "llamacpp-single", "ram_total_bytes": 68719476736, "ram_available_bytes": 51539607552, "gpus": [{"vendor": "amd", "vram_total_mib": 24576, "vram_free_mib": 100}]}"#,
    )
    .unwrap();
    let _procs = crate::kit::test_env::EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
    let _hw_guard = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
    let _skip = crate::kit::test_env::EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_tokio.block_on(async {
        let big_loaded = Arc::new(AtomicBool::new(true));
        let unloaded = Arc::new(Mutex::new(Vec::<String>::new()));

        let loaded_get = Arc::clone(&big_loaded);
        let loaded_post = Arc::clone(&big_loaded);
        let unloaded_post = Arc::clone(&unloaded);
        let app = Router::new()
            .route(
                "/models",
                get(move || {
                    let is_loaded = loaded_get.load(Ordering::SeqCst);
                    async move {
                        let st = if is_loaded { "loaded" } else { "unloaded" };
                        Json(serde_json::json!({
                            "data": [
                                {"id": "big", "status": {"value": st}},
                                {"id": "other", "status": {"value": "unloaded"}}
                            ]
                        }))
                    }
                }),
            )
            .route(
                "/models/unload",
                post(move |Json(body): Json<serde_json::Value>| {
                    let loaded_post = Arc::clone(&loaded_post);
                    let unloaded_post = Arc::clone(&unloaded_post);
                    async move {
                        if let Some(m) = body.get("model").and_then(serde_json::Value::as_str) {
                            unloaded_post.lock().unwrap().push(m.to_string());
                            if m == "big" {
                                loaded_post.store(false, Ordering::SeqCst);
                            }
                        }
                        Json(serde_json::json!({ "ok": true }))
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Impossible reserve thresholds with zero wait timeout ensure acquire_for()
        // rejects any fresh load, while an already-loaded model short-circuits first.
        std::fs::write(
            dir.join("config.json"),
            serde_json::json!({
                "resources": {
                    "ram": { "min_gib": 999999.0 },
                    "vram": { "min_gib": 999999.0 },
                    "load_queue_timeout_s": 0.0
                }
            })
            .to_string(),
        )
        .unwrap();
        // Simulate a running router tracked by server.json so proc_running("server") is true.
        std::fs::write(
            dir.join("server.json"),
            serde_json::json!({ "pid": std::process::id(), "port": port }).to_string(),
        )
        .unwrap();
        let cfg_single = crate::config::Config::from_value(&serde_json::json!({
            "runtime": "llamacpp",
            "backend_port": port,
            "host": "127.0.0.1",
            "models": {
                "big": { "source": "org/big:Q4_K_M", "memory_gib": 24.0 },
                "other": { "source": "org/other:Q4_K_M", "memory_gib": 1.0 }
            },
            "slots": [
                { "name": "slot1", "node": "local", "memory_gib": 24.0 },
                { "name": "worker-gpu", "node": "worker-1", "memory_gib": 6.0 }
            ]
        }))
        .unwrap();
        let rt_single = super::NativeRuntime::new(cfg_single, dir.clone());
        let loaded_res = rt_single.load_slot("big", "slot1", true).await;
        let target = loaded_res.expect("already-loaded model must bypass reserve_gate");
        assert_eq!(target.url, format!("http://127.0.0.1:{port}"));
        assert!(unloaded.lock().unwrap().is_empty());

        // Loading a different model on a single-local-GPU-slot host must unload
        // the stale model before checking reserves.
        let unloaded_res = rt_single.load_slot("other", "slot1", true).await;
        assert!(
            unloaded_res.is_err(),
            "unloaded model must still be gated by reserve_gate"
        );
        assert_eq!(unloaded.lock().unwrap().as_slice(), &["big"]);
        assert!(!big_loaded.load(Ordering::SeqCst));

        // On a host with 2 local GPU slots, do not auto-unload another loaded model
        // because the sibling local GPU slot may own it.
        big_loaded.store(true, Ordering::SeqCst);
        unloaded.lock().unwrap().clear();
        let cfg_multi = crate::config::Config::from_value(&serde_json::json!({
            "runtime": "llamacpp",
            "backend_port": port,
            "host": "127.0.0.1",
            "models": {
                "big": { "source": "org/big:Q4_K_M", "memory_gib": 24.0 },
                "other": { "source": "org/other:Q4_K_M", "memory_gib": 1.0 }
            },
            "slots": [
                { "name": "slot1", "node": "local", "memory_gib": 24.0 },
                { "name": "slot2", "node": "local", "memory_gib": 24.0 }
            ]
        }))
        .unwrap();
        let rt_multi = super::NativeRuntime::new(cfg_multi, dir.clone());
        let multi_res = rt_multi.load_slot("other", "slot1", true).await;
        assert!(multi_res.is_err());
        assert!(unloaded.lock().unwrap().is_empty());
        assert!(big_loaded.load(Ordering::SeqCst));
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_cached_model_size_sums_single_snapshot_quant_shards_without_double_counting() {
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("hf-shard-probe");
    let repo_root = dir.join("models--unsloth--Qwen4-35B-A3B-GGUF");
    let snap_old = repo_root.join("snapshots/oldrev/UD-IQ4_XS");
    let snap_new = repo_root.join("snapshots/newrev/UD-IQ4_XS");
    std::fs::create_dir_all(&snap_old).unwrap();
    std::fs::create_dir_all(&snap_new).unwrap();
    std::fs::create_dir_all(repo_root.join("refs")).unwrap();
    std::fs::write(repo_root.join("refs/main"), "newrev\n").unwrap();
    std::fs::write(
        snap_old.join("Qwen4-UD-IQ4_XS-00001-of-00002.gguf"),
        vec![0u8; 4 * 1024 * 1024],
    )
    .unwrap();
    std::fs::write(
        snap_new.join("Qwen4-UD-IQ4_XS-00001-of-00002.gguf"),
        vec![0u8; 4 * 1024 * 1024],
    )
    .unwrap();
    std::fs::write(
        snap_new.join("Qwen4-UD-IQ4_XS-00002-of-00002.gguf"),
        vec![0u8; 2 * 1024 * 1024],
    )
    .unwrap();
    std::fs::write(
        snap_new.join("Qwen4-mmproj-BF16.gguf"),
        vec![0u8; 1024 * 1024],
    )
    .unwrap();

    std::env::set_var("HF_HUB_CACHE", &dir);
    let spec = crate::config::ModelSpec {
        source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".into()),
        raw: serde_json::json!({ "pinned_revision": "newrev" }),
        ..Default::default()
    };
    let gib = super::probe_cached_model_size_gib(&spec).expect("probed size");
    let expected = (6.0 * 1024.0 * 1024.0) / 1024.0_f64.powi(3);
    assert!(
        (gib - expected).abs() < 1e-5,
        "got {gib}, expected {expected}"
    );

    // Path traversal `..` in pinned_revision must be rejected rather than walking all snapshots.
    let traversal_spec = crate::config::ModelSpec {
        source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".into()),
        raw: serde_json::json!({ "pinned_revision": ".." }),
        ..Default::default()
    };
    let trav_gib =
        super::probe_cached_model_size_gib(&traversal_spec).expect("fallback single snap");
    std::env::remove_var("HF_HUB_CACHE");
    assert!(
        (trav_gib - expected).abs() < 1e-5,
        "pinned_revision '..' must not double-count snapshots: got {trav_gib}, expected {expected}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn isolated_slot_reaps_spawned_server_on_load_failure_and_none_model_unload() {
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use tokio::net::TcpListener;

    let dir = crate::kit::test_env::unique_temp_dir("isolated-slot-leak");
    let fake_bin = dir.join("fake-llama-server.sh");
    std::fs::write(&fake_bin, "#!/bin/sh\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Pick a free base port pair (base_port, base_port + 1 for idx=1 isolated slot).
    let probe_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let iso_port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);
    let base_port = iso_port.saturating_sub(1);

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_tokio.block_on(async {
        let state_json = dir.join("server-local-cpu.json");
        let state_json_watch = state_json.clone();
        let captured_pid = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
        let captured_pid_bg = std::sync::Arc::clone(&captured_pid);

        // Once spawn_proc writes server-local-cpu.json, bind iso_port so /models succeeds
        // while POST /models/load fails with HTTP 500.
        let bg = tokio::spawn(async move {
            for _ in 0..100 {
                if let Ok(raw) = std::fs::read_to_string(&state_json_watch) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(p) = v.get("pid").and_then(serde_json::Value::as_i64) {
                            captured_pid_bg.store(p, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let app = Router::new()
                .route(
                    "/models",
                    get(|| async { Json(serde_json::json!({"data": []})) }),
                )
                .route(
                    "/models/load",
                    post(|| async {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({"error": "simulated load failure"})),
                        )
                    }),
                );
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", iso_port)).await {
                let _ = axum::serve(listener, app).await;
            }
        });

        let cfg = crate::config::Config::from_value(&serde_json::json!({
            "runtime": "llamacpp",
            "server_bin": fake_bin.to_string_lossy(),
            "backend_port": base_port,
            "host": "127.0.0.1",
            "start_timeout": 5.0,
            "load_timeout": 3.0,
            "models": {
                "tiny": { "source": "org/tiny:Q4_K_M", "memory_gib": 0.1 }
            },
            "slots": [
                { "name": "slot1", "node": "local", "device": "gpu", "memory_gib": 8.0 },
                { "name": "local-cpu", "node": "local", "device": "cpu", "memory_gib": 8.0 }
            ]
        }))
        .unwrap();
        let slot_cfg = cfg.slots[1].clone();
        let rt = super::NativeRuntime::new(cfg, dir.clone());
        let res = rt
            .load_isolated_slot(
                "tiny",
                "local-cpu",
                1,
                &slot_cfg,
                crate::config::ExecutionMode::Cpu,
            )
            .await;
        bg.abort();
        assert!(res.is_err(), "expected /models/load HTTP 500 to fail");

        let spawned_pid = captured_pid.load(std::sync::atomic::Ordering::SeqCst);
        assert!(spawned_pid > 0, "expected spawn_proc to record child pid");
        assert!(
            !state_json.exists(),
            "failed isolated load left server-local-cpu.json behind"
        );
        assert!(
            !super::pid_alive(spawned_pid),
            "failed isolated load leaked background process pid={spawned_pid}"
        );

        // Part 2: unload_slot(None, "local-cpu") must reap an orphaned server-local-cpu process.
        let orphan = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let orphan_pid = orphan.id() as i64;
        super::track_child(orphan);
        std::fs::write(
            &state_json,
            serde_json::json!({
                "pid": orphan_pid,
                "port": iso_port,
                "slot": "local-cpu",
                "device": "cpu",
                "model": "tiny"
            })
            .to_string(),
        )
        .unwrap();
        rt.unload_slot(None, "local-cpu").await.unwrap();
        assert!(
            !state_json.exists(),
            "unload_slot(None, slot) left server-local-cpu.json behind"
        );
        assert!(
            !super::pid_alive(orphan_pid),
            "unload_slot(None, slot) left orphaned pid={orphan_pid} alive"
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn stop_pid_escalates_sigkill_to_sigterm_ignoring_grandchild_in_process_group() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let dir = crate::kit::test_env::unique_temp_dir("stop-pid-pgid");
    let gc_file = dir.join("grandchild.pid");
    let script = format!(
        "sh -c \"trap '' TERM; exec sleep 30\" & echo $! > '{}'; exec sleep 30",
        gc_file.display()
    );
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let child = cmd.spawn().expect("spawn process group leader");
    let leader_pid = child.id() as i64;
    super::track_child(child);

    let mut gc_pid: i64 = 0;
    for _ in 0..50 {
        if let Ok(raw) = std::fs::read_to_string(&gc_file) {
            if let Ok(p) = raw.trim().parse::<i64>() {
                gc_pid = p;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gc_pid > 0, "failed capturing grandchild pid");
    assert!(super::pid_alive(gc_pid), "grandchild should start alive");

    super::stop_pid(leader_pid);
    let still_alive = super::pid_alive(gc_pid);
    if still_alive {
        // Clean up leaked test grandchild before failing RED assertion.
        unsafe {
            let _ = libc::kill(gc_pid as i32, libc::SIGKILL);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !still_alive,
        "stop_pid returned after group leader exited on SIGTERM while SIGTERM-ignoring grandchild pid={gc_pid} survived"
    );
}

#[test]
fn parse_ps_stat_detects_macos_bsd_zombie_states() {
    assert!(super::proc::parse_ps_stat_is_zombie("Z\n"));
    assert!(super::proc::parse_ps_stat_is_zombie("  Z+ \n"));
    assert!(super::proc::parse_ps_stat_is_zombie("ZN\n"));
    assert!(super::proc::parse_ps_stat_is_zombie("X\n"));
    assert!(!super::proc::parse_ps_stat_is_zombie("S+\n"));
    assert!(!super::proc::parse_ps_stat_is_zombie("R\n"));
    assert!(!super::proc::parse_ps_stat_is_zombie("   \n"));
}
