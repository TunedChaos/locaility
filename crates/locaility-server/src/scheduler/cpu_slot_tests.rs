// crates/locaility-server/src/scheduler/cpu_slot_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-cutting unit tests for issue #27 (simultaneous GPU + CPU model
//! slots): device targeting and "device:cpu"/"device:gpu" pins, per-slot
//! keep_warm and idle_timeout_s reaping, the RAM-only CPU reserve check, and
//! the isolated per-slot CPU llama-server argv/env generation. Wired into
//! main.rs via #[path = "cpu_slot_tests.rs"].
//!
//! Companion coverage lives next to each module (no duplication here):
//! independent GPU/CPU reserve queues in reserve_gate.rs, the hybrid planner
//! layout in planner.rs, and CPU-preference routing in selector_tests.rs.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::config::{Config, ModelSpec, SlotConfig};
use crate::device::{effective_device, explicit_cpu, model_fits_device, pin_targets_device};
use crate::kit::test_env::{lock_env, EnvGuard};
use crate::resources::check_load_for_device;
use crate::runtime::builders::{
    llamacpp_cpu_argv, llamacpp_cpu_env, render_slot_models_ini, router_slot_count,
};
use crate::sched_admin::idle_reap_due;
use crate::scheduler::{Slot, SlotState};

fn slot_cfg(device: Option<&str>) -> SlotConfig {
    SlotConfig {
        device: device.map(str::to_string),
        ..SlotConfig::default()
    }
}

#[test]
fn effective_device_slot_override_wins_over_profile() {
    // An explicit slot device always wins, on both profile kinds.
    assert_eq!(
        effective_device(&slot_cfg(Some("cpu")), "llamacpp-single"),
        "cpu"
    );
    assert_eq!(effective_device(&slot_cfg(Some("gpu")), "cpu"), "gpu");
    // Case-insensitive and whitespace-tolerant.
    assert_eq!(
        effective_device(&slot_cfg(Some("CPU")), "llamacpp-single"),
        "cpu"
    );
    assert_eq!(effective_device(&slot_cfg(Some(" gpu ")), "cpu"), "gpu");
}

#[test]
fn effective_device_follows_profile_without_override() {
    // No slot device: CPU-only profiles default slots to CPU, every other
    // profile (including unknown or empty) stays GPU-capable.
    assert_eq!(effective_device(&slot_cfg(None), "cpu"), "cpu");
    assert_eq!(effective_device(&slot_cfg(None), "llamacpp-single"), "gpu");
    assert_eq!(effective_device(&slot_cfg(None), "mlx-apple"), "gpu");
    assert_eq!(effective_device(&slot_cfg(None), ""), "gpu");
}

#[test]
fn model_device_targets_matching_slots_only() {
    // "any" (or empty) fits every slot; "cpu"/"gpu" fit only their device.
    assert!(model_fits_device("any", "cpu"));
    assert!(model_fits_device("any", "gpu"));
    assert!(model_fits_device("", "gpu"));
    assert!(model_fits_device("cpu", "cpu"));
    assert!(!model_fits_device("cpu", "gpu"));
    assert!(model_fits_device("gpu", "gpu"));
    assert!(!model_fits_device("gpu", "cpu"));
    // Values are case-insensitive.
    assert!(model_fits_device("CPU", "cpu"));
    assert!(model_fits_device("Any", "gpu"));
}

#[test]
fn device_pins_target_their_device_only() {
    // "device:cpu"/"device:gpu" pins match the slot's effective device; any
    // other pin string never matches here.
    assert!(pin_targets_device("device:cpu", "cpu"));
    assert!(pin_targets_device("device:CPU", "cpu"));
    assert!(pin_targets_device("device:gpu", "gpu"));
    assert!(!pin_targets_device("device:gpu", "cpu"));
    assert!(!pin_targets_device("device:cpu", "gpu"));
    assert!(!pin_targets_device("device:", "cpu"));
    assert!(!pin_targets_device("node:n1", "cpu"));
    assert!(!pin_targets_device("slot1", "cpu"));
}

#[test]
fn explicit_cpu_requires_the_device_field() {
    // Only an explicit device: "cpu" triggers the dedicated CPU server; the
    // profile-derived device does not.
    assert!(explicit_cpu(&slot_cfg(Some("cpu"))));
    assert!(explicit_cpu(&slot_cfg(Some("CPU"))));
    assert!(explicit_cpu(&slot_cfg(Some(" cpu "))));
    assert!(!explicit_cpu(&slot_cfg(Some("gpu"))));
    assert!(!explicit_cpu(&slot_cfg(None)));
}

fn reap_slot(keep_warm: bool, idle_timeout_s: Option<u64>) -> Slot {
    Slot {
        name: "local-cpu".to_string(),
        uuid: crate::slot_identity::deterministic_uuid("slot", "local:local-cpu"),
        node_uuid: crate::slot_identity::deterministic_uuid("host", "local"),
        role: "general".to_string(),
        node: "local".to_string(),
        gpus: Vec::new(),
        memory_gib: 8.0,
        max_concurrency: 1,
        model: Some("small-7b".to_string()),
        api_model: None,
        state: SlotState::Ready,
        in_flight: 0,
        last_used: Some(1000.0),
        loaded_at: Some(900.0),
        base_url: None,
        held_by: None,
        device: "cpu".to_string(),
        keep_warm,
        idle_timeout_s,
        last_error: None,
        last_agent: None,
        last_task: None,
        shard_nodes: Vec::new(),
        allow_cpu_shards: false,
        shard_plan: None,
    }
}

#[test]
fn keep_warm_slots_are_never_reaped() {
    // keep_warm wins over every timeout, however idle the slot is.
    let slot = reap_slot(true, None);
    assert!(!idle_reap_due(&slot, 60, 1060.0));
    assert!(!idle_reap_due(&slot, 60, 100_000.0));
    let override_slot = reap_slot(true, Some(5));
    assert!(!idle_reap_due(&override_slot, 60, 100_000.0));
}

#[test]
fn per_slot_idle_timeout_overrides_gateway_default() {
    // A per-slot timeout of 30 s reaps before the 600 s gateway default.
    let slot = reap_slot(false, Some(30));
    assert!(idle_reap_due(&slot, 600, 1060.0));
    // But not before its own timeout has elapsed.
    assert!(!idle_reap_due(&slot, 600, 1020.0));
    // With no per-slot timeout the gateway default applies.
    let plain = reap_slot(false, None);
    assert!(idle_reap_due(&plain, 60, 1060.0));
    assert!(!idle_reap_due(&plain, 60, 1030.0));
    // A gateway default of 0 with no per-slot override disables reaping.
    assert!(!idle_reap_due(&plain, 0, 100_000.0));
}

#[test]
fn per_slot_zero_timeout_disables_reaping() {
    // idle_timeout_s: 0 turns the slot off even when the gateway default
    // would still reap (issue #27: 0 means "never").
    let slot = reap_slot(false, Some(0));
    assert!(!idle_reap_due(&slot, 600, 100_000.0));
    let both_zero = reap_slot(false, Some(0));
    assert!(!idle_reap_due(&both_zero, 0, 100_000.0));
}

#[test]
fn reaping_requires_idle_ready_slot() {
    // Only a Ready slot with no in-flight work is ever due.
    let mut slot = reap_slot(false, None);
    slot.state = SlotState::Loading;
    assert!(!idle_reap_due(&slot, 60, 100_000.0));
    let mut busy = reap_slot(false, None);
    busy.in_flight = 1;
    assert!(!idle_reap_due(&busy, 60, 100_000.0));
}

#[test]
fn cpu_reserve_check_skips_vram_but_gpu_does_not() {
    // Fake a GPU host with almost no free VRAM. A CPU load enforces only the
    // RAM reserve and must pass; a GPU load on the same host must fail the
    // VRAM reserve check (issue #27: CPU slots never wait on VRAM headroom).
    let _lock = lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-cpu-reserve-test");
    let hw = dir.join("hw.json");
    fs::write(
        &hw,
        r#"{"profile": "llamacpp-single", "ram_total_bytes": 68719476736, "ram_available_bytes": 51539607552, "gpus": [{"vendor": "amd", "vram_total_mib": 24576, "vram_free_mib": 100}]}"#,
    )
    .unwrap();
    let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
    let _hw_guard = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
    let _skip = EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");
    assert!(
        check_load_for_device(&dir, None, "cpu").is_ok(),
        "CPU load must skip the VRAM reserve check"
    );
    let err = check_load_for_device(&dir, None, "gpu")
        .expect_err("GPU load must hit the VRAM reserve on the fake host");
    assert!(err.contains("VRAM"), "unexpected: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn cpu_llamacpp_argv_is_cpu_only_with_explicit_port() {
    let cfg = Config::default();
    let argv = llamacpp_cpu_argv(&cfg, Path::new("/tmp/cpu-slot.ini"), 8081);
    assert_eq!(argv[0], "llama-server");
    let pairs: Vec<(&str, &str)> = argv
        .windows(2)
        .map(|w| (w[0].as_str(), w[1].as_str()))
        .collect();
    assert!(pairs.contains(&("--n-gpu-layers", "0")), "{argv:?}");
    assert!(pairs.contains(&("--models-max", "1")), "{argv:?}");
    assert!(pairs.contains(&("--port", "8081")), "{argv:?}");
    assert!(pairs.contains(&("--host", cfg.host.as_str())), "{argv:?}");
    assert!(
        pairs.contains(&("--models-preset", "/tmp/cpu-slot.ini")),
        "{argv:?}"
    );
}

#[test]
fn cpu_llamacpp_argv_honors_custom_bin_and_args() {
    let cfg = Config {
        server_bin: Some("/opt/bin/llama-server".to_string()),
        server_args: vec!["--threads".to_string(), "4".to_string()],
        ..Config::default()
    };
    let argv = llamacpp_cpu_argv(&cfg, Path::new("/tmp/cpu.ini"), 9090);
    assert_eq!(argv[0], "/opt/bin/llama-server");
    assert_eq!(&argv[argv.len() - 2..], ["--threads", "4"]);
}

#[test]
fn cpu_llamacpp_env_hides_every_gpu_backend() {
    // All four visibility variables are present and empty, so the dedicated
    // CPU server cannot touch any GPU.
    let env = llamacpp_cpu_env();
    let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "CUDA_VISIBLE_DEVICES",
            "HIP_VISIBLE_DEVICES",
            "ROCR_VISIBLE_DEVICES",
            "GGML_VK_VISIBLE_DEVICES"
        ]
    );
    assert!(env.iter().all(|(_, v)| v.is_empty()), "{env:?}");
}

#[test]
fn router_slot_count_excludes_explicit_cpu_slots() {
    // The shared router only serves non-CPU slots; explicit device: "cpu"
    // slots get dedicated processes and never count toward --models-max.
    let mixed = Config {
        slots: vec![
            slot_cfg(None),
            SlotConfig {
                name: "cpu-small".to_string(),
                device: Some("cpu".to_string()),
                ..SlotConfig::default()
            },
        ],
        ..Config::default()
    };
    assert_eq!(router_slot_count(&mixed), 1);
    let all_gpu = Config {
        slots: vec![slot_cfg(None), slot_cfg(Some("gpu"))],
        ..Config::default()
    };
    assert_eq!(router_slot_count(&all_gpu), 2);
    let cpu_only = Config {
        slots: vec![SlotConfig {
            name: "cpu-only".to_string(),
            device: Some("cpu".to_string()),
            ..SlotConfig::default()
        }],
        ..Config::default()
    };
    assert_eq!(router_slot_count(&cpu_only), 1);
    // No slots at all: the default slot stays on the router.
    let none = Config::default();
    assert_eq!(router_slot_count(&none), 1);
}

#[test]
fn slot_models_ini_holds_exactly_one_model() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "cpu-small".into(),
        ModelSpec {
            source: Some("org/Small-7B-GGUF:Q4_K_M".into()),
            ..ModelSpec::default()
        },
    );
    let ini = render_slot_models_ini(&cfg, "cpu-small");
    assert!(ini.contains("version = 1"), "{ini}");
    assert!(ini.contains("[*]"), "{ini}");
    assert!(ini.contains("load-on-startup = false"), "{ini}");
    assert!(ini.contains("[cpu-small]"), "{ini}");
    assert!(ini.contains("hf-repo = org/Small-7B-GGUF:Q4_K_M"), "{ini}");
    // An unknown model yields an empty preset rather than a broken file.
    assert!(render_slot_models_ini(&cfg, "missing").is_empty());

    // GPU defaults and model presets (Vulkan0 / n-gpu-layers = 99) must not
    // leak into a dedicated CPU slot INI.
    cfg.defaults.insert("device".into(), json!("Vulkan0"));
    cfg.defaults.insert("n-gpu-layers".into(), json!(99));
    cfg.defaults.insert("flash-attn".into(), json!("on"));
    cfg.models
        .get_mut("cpu-small")
        .unwrap()
        .preset
        .insert("device".into(), json!("CUDA0"));
    let cpu_ini = render_slot_models_ini(&cfg, "cpu-small");
    assert!(!cpu_ini.contains("Vulkan0"), "{cpu_ini}");
    assert!(!cpu_ini.contains("CUDA0"), "{cpu_ini}");
    assert!(!cpu_ini.contains("n-gpu-layers = 99"), "{cpu_ini}");
    assert!(cpu_ini.contains("n-gpu-layers = 0"), "{cpu_ini}");
    assert!(cpu_ini.contains("flash-attn = on"), "{cpu_ini}");
}

#[test]
fn failed_nvme_load_slot_releases_drive_lease() {
    let _lock = crate::kit::test_env::lock_env();
    let _slow = crate::kit::test_env::EnvGuard::set("LOCAILITY_ALLOW_SLOW_DISK", "1");
    let _skip = crate::kit::test_env::EnvGuard::set("LOCAILITY_SKIP_RESERVE_CHECK", "1");
    let dir = crate::kit::test_env::unique_temp_dir("nvme-lease-fail");
    let fake_gguf = dir.join("fake.gguf");
    std::fs::write(&fake_gguf, b"gguf").unwrap();
    let slot_name = "nvme-lease-fail-slot";
    crate::reserve_gate::release_drive_slot(slot_name);

    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "server_bin": dir.join("missing-llama-server").to_string_lossy(),
        "backend_port": 58900,
        "host": "127.0.0.1",
        "models": {
            "nvme-m": {
                "source": fake_gguf.to_string_lossy(),
                "memory_gib": 0.1,
                "allow_disk_offload": true
            }
        },
        "slots": [
            {
                "name": slot_name,
                "node": "local",
                "device": "cpu",
                "execution_mode": "nvme",
                "memory_gib": 8.0
            }
        ]
    }))
    .unwrap();

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt = crate::runtime::NativeRuntime::new(cfg, dir.clone());
    let res = rt_tokio.block_on(rt.load_slot("nvme-m", slot_name, false));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        res.is_err(),
        "expected missing server_bin to fail load_slot"
    );
    let leaked = crate::reserve_gate::active_drive_leases().contains_key(slot_name);
    crate::reserve_gate::release_drive_slot(slot_name);
    assert!(
        !leaked,
        "failed load_slot leaked per-drive NVMe lease for '{slot_name}'"
    );
}

#[cfg(unix)]
#[test]
fn admin_unload_reaps_orphaned_isolated_process_on_empty_slot() {
    use std::process::{Command, Stdio};
    use std::sync::{Arc, RwLock};

    let dir = crate::kit::test_env::unique_temp_dir("admin-unload-orphan");
    let slot_name = "local-nvme-orphan";
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "backend_port": 58920,
        "host": "127.0.0.1",
        "slots": [
            {
                "name": slot_name,
                "node": "local",
                "device": "cpu",
                "execution_mode": "nvme",
                "memory_gib": 8.0
            }
        ]
    }))
    .unwrap();
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let controller = crate::controller::Controller::Native {
        cfg: Arc::clone(&shared_cfg),
        state_dir: dir.clone(),
    };
    let scheduler = crate::scheduler::Scheduler::new(Arc::clone(&shared_cfg), controller);

    let spawn_orphan = |state_json: &std::path::Path| -> i64 {
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dummy orphan");
        let pid = child.id() as i64;
        std::fs::write(
            state_json,
            json!({
                "pid": pid,
                "port": 58970,
                "slot": slot_name,
                "device": "nvme",
                "model": "wedged-model"
            })
            .to_string(),
        )
        .unwrap();
        crate::runtime::track_child(child);
        pid
    };

    let state_json = dir.join(format!("server-{slot_name}.json"));
    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_tokio.block_on(async {
        // Case 1: explicit slot admin_unload when scheduler thinks slot.model is None.
        let pid1 = spawn_orphan(&state_json);
        scheduler
            .admin_unload(None, Some(slot_name), false)
            .await
            .unwrap();
        let leaked1 = state_json.exists() || crate::runtime::pid_alive(pid1);
        if leaked1 {
            crate::runtime::stop_pid(pid1);
            let _ = std::fs::remove_file(&state_json);
        }
        assert!(
            !leaked1,
            "admin_unload(slot) skipped empty scheduler slot and left orphaned server-{slot_name} running"
        );

        // Case 2: cooperative unload `all: true` (`llm-use down`) also reaps empty-slot orphans.
        let pid2 = spawn_orphan(&state_json);
        let caller = crate::contention::Caller::from_body(&json!({}));
        scheduler
            .admin_unload_cooperative(None, None, true, &caller)
            .await
            .unwrap();
        let leaked2 = state_json.exists() || crate::runtime::pid_alive(pid2);
        if leaked2 {
            crate::runtime::stop_pid(pid2);
            let _ = std::fs::remove_file(&state_json);
        }
        assert!(
            !leaked2,
            "admin_unload_cooperative(all=true) skipped empty scheduler slot and left orphaned server-{slot_name} running"
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}
