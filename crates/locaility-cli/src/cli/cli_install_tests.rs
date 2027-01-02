// crates/locaility-cli/src/cli/cli_install_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility install` / `locaility update` slot preservation
//! and live per-node hardware drift checks (issue #60).

use std::fs;
use std::path::PathBuf;

use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::cli_install::{check_fleet_hardware_drift, cmd_install_with_info};
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::hardware_caps::DriftKind;

fn temp_state(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "locaility-cli-install-{tag}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sample_hw(vram_gib: u64, profile: &str) -> HardwareInfo {
    HardwareInfo {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpu: "Test CPU".into(),
        cpu_count: 8,
        ram_total_bytes: 64 * GIB,
        ram_available_bytes: 40 * GIB,
        gpus: if vram_gib > 0 {
            vec![GpuInfo {
                vendor: "nvidia".into(),
                index: 0,
                name: "Test GPU".into(),
                vram_total_mib: vram_gib * 1024,
                vram_free_mib: vram_gib * 1024,
                unified: Some(false),
            }]
        } else {
            Vec::new()
        },
        gpu_count: usize::from(vram_gib > 0),
        disk_free_bytes: 200 * GIB,
        models_dir: None,
        profile: profile.into(),
        reasons: vec!["test fixture".into()],
        probed_at_ms: 1_730_000_000_000,
        ..Default::default()
    }
}

#[test]
fn update_preserves_user_pinned_slots_and_remote_worker_slots() {
    let dir = temp_state("preserve");
    let cfg_path = dir.join("config.json");
    let initial = json!({
        "runtime": "llamacpp",
        "profile": "llamacpp-single",
        "layout": {"id": "1", "name": "1 large model", "context": 32768, "examples": []},
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 10.5, "max_concurrency": 1, "tensor_parallel_size": 1},
            {"name": "worker-slot", "node": "worker-a", "role": "general", "memory_gib": 14.0, "max_concurrency": 1}
        ],
        "models": {}
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

    let argv: Vec<String> = ["--yes", "--no-rules", "--no-link"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let code = cmd_install_with_info(&argv, &dir, true, Some(sample_hw(24, "llamacpp-single")));
    assert_eq!(code, 0);

    let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let slots = after["slots"].as_array().expect("slots array");
    assert_eq!(slots.len(), 2);
    // Legacy "slot1" auto-migrates to descriptive "local-gpu" while preserving custom memory_gib and custom worker slot names.
    assert_eq!(slots[0]["name"], "local-gpu");
    assert!(crate::slot_identity::is_valid_uuid(
        slots[0]["uuid"].as_str().unwrap_or("")
    ));
    assert!((slots[0]["memory_gib"].as_f64().unwrap() - 10.5).abs() < 1e-9);
    assert_eq!(slots[1]["name"], "worker-slot");
    assert!(crate::slot_identity::is_valid_uuid(
        slots[1]["uuid"].as_str().unwrap_or("")
    ));
    assert_eq!(slots[1]["node"], "worker-a");
    assert!((slots[1]["memory_gib"].as_f64().unwrap() - 14.0).abs() < 1e-9);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reconfigure_rebuilds_local_slots_while_keeping_remote_slots() {
    let dir = temp_state("reconfigure");
    let cfg_path = dir.join("config.json");
    let initial = json!({
        "runtime": "llamacpp",
        "profile": "llamacpp-single",
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 10.5, "max_concurrency": 1},
            {"name": "worker-slot", "node": "worker-a", "role": "general", "memory_gib": 14.0, "max_concurrency": 1}
        ],
        "models": {}
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

    let argv: Vec<String> = [
        "--yes",
        "--reconfigure",
        "--no-rules",
        "--no-link",
        "--offline",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let code = cmd_install_with_info(&argv, &dir, true, Some(sample_hw(24, "llamacpp-single")));
    assert_eq!(code, 0);

    let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let slots = after["slots"].as_array().expect("slots array");
    assert!(
        slots
            .iter()
            .any(|s| s["name"] == "worker-slot" && s["node"] == "worker-a"),
        "expected remote worker slot preserved after --reconfigure: {slots:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fleet_hardware_drift_detects_local_upgrade_and_remote_downgrade() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/hardware",
        get(|| async {
            Json(json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Worker CPU",
                "cpu_count": 8,
                "ram_total_bytes": 32 * GIB,
                "ram_available_bytes": 20 * GIB,
                "disk_free_bytes": 150 * GIB,
                "gpus": [{
                    "vendor": "nvidia",
                    "index": 0,
                    "name": "Worker GPU",
                    "vram_total_mib": 12 * 1024,
                    "vram_free_mib": 12 * 1024,
                    "unified": false
                }],
                "gpu_count": 1,
                "profile": "llamacpp-single",
                "probed_at_ms": 1_730_000_000_000u64
            }))
        }),
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Local upgraded to 24 GiB (live shared budget 20.4 GiB) while slot1 is
    // still pinned at 10.0 GiB; remote worker downgraded to 12 GiB (live
    // shared budget 10.0 GiB) while slot2 is configured for 20.0 GiB.
    let cfg_val = json!({
        "runtime": "llamacpp",
        "profile": "llamacpp-single",
        "nodes": {
            "worker-b": {
                "url": format!("http://{addr}"),
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 10.0, "device": "gpu"},
            {"name": "slot2", "node": "worker-b", "role": "general", "memory_gib": 20.0, "device": "gpu"}
        ]
    });
    let local_hw = sample_hw(24, "llamacpp-single");
    let report =
        tokio::task::spawn_blocking(move || check_fleet_hardware_drift(&cfg_val, &local_hw))
            .await
            .unwrap();
    assert!(report.probe_errors.is_empty(), "{:?}", report.probe_errors);
    assert_eq!(report.probed_nodes, 2);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.node == "local" && w.kind == DriftKind::Upgrade),
        "expected local upgrade warning: {:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.node == "worker-b" && w.kind == DriftKind::Downgrade),
        "expected remote downgrade warning: {:?}",
        report.warnings
    );

    task.abort();
}

#[test]
fn gateway_python_flag_is_retired_with_exit_2() {
    let dir = temp_state("retired-python");
    let argv: Vec<String> = ["--yes", "--gateway", "python", "--no-rules", "--no-link"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let code = cmd_install_with_info(&argv, &dir, false, Some(sample_hw(24, "llamacpp-single")));
    assert_eq!(code, 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn no_build_installs_current_binary_and_multicall_links() {
    let dir = temp_state("nobuild");
    let bin_dir = dir.join("bin");
    let argv: Vec<String> = [
        "--yes",
        "--no-build",
        "--no-rules",
        "--bin-dir",
        bin_dir.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let code = cmd_install_with_info(&argv, &dir, false, Some(sample_hw(24, "llamacpp-single")));
    assert_eq!(code, 0);
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    assert!(bin_dir.join(exe_name).is_file());
    let after: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(after["gateway"]["impl"], "rust");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dry_run_leaves_state_dir_untouched() {
    let dir = temp_state("dry-run");
    let argv: Vec<String> = ["--dry-run", "--no-rules", "--no-link"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let code = cmd_install_with_info(&argv, &dir, false, Some(sample_hw(24, "llamacpp-single")));
    assert_eq!(code, 0);
    assert!(!dir.join("config.json").exists());
    assert!(!dir.join("installed-version").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn worker_role_dry_run_records_nothing_and_skips_rules() {
    let _lock = crate::kit::test_env::lock_env();
    let dir = temp_state("worker-role");
    let _h = crate::kit::test_env::EnvGuard::set("HOME", &dir);
    let _p = crate::kit::test_env::EnvGuard::set("USERPROFILE", &dir);
    let argv: Vec<String> = ["--role", "worker", "--dry-run", "--no-link"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let code = cmd_install_with_info(&argv, &dir, false, Some(sample_hw(12, "llamacpp-single")));
    assert_eq!(code, 0);
    assert!(!dir.join("config.json").exists());
    assert!(!dir.join(".config/locaility/node.env").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn install_with_resources_light_sizes_slots_to_light_reserve_without_drift() {
    let dir = temp_state("light-install");
    let cfg_path = dir.join("config.json");
    let argv: Vec<String> = [
        "--yes",
        "--resources",
        "light",
        "--no-rules",
        "--no-link",
        "--offline",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let hw = sample_hw(8, "llamacpp-single");
    let code = cmd_install_with_info(&argv, &dir, false, Some(hw.clone()));
    assert_eq!(code, 0);

    let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(after["resources"]["preset"], "light");
    let slots = after["slots"].as_array().expect("slots array");
    assert!((slots[0]["memory_gib"].as_f64().unwrap() - 4.0).abs() < 1e-9);

    let report = check_fleet_hardware_drift(&after, &hw);
    assert!(
        report.warnings.is_empty(),
        "unexpected drift after light install: {:?}",
        report.warnings
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reconfigure_uses_saved_state_dir_resources_preset() {
    let dir = temp_state("light-reconfigure");
    let cfg_path = dir.join("config.json");
    let initial = json!({
        "runtime": "llamacpp",
        "profile": "llamacpp-single",
        "resources": {"preset": "light"},
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 6.0, "device": "gpu"}
        ],
        "models": {}
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

    let argv: Vec<String> = [
        "--yes",
        "--reconfigure",
        "--no-rules",
        "--no-link",
        "--offline",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let hw = sample_hw(8, "llamacpp-single");
    let code = cmd_install_with_info(&argv, &dir, true, Some(hw.clone()));
    assert_eq!(code, 0);

    let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let slots = after["slots"].as_array().expect("slots array");
    assert!((slots[0]["memory_gib"].as_f64().unwrap() - 4.0).abs() < 1e-9);

    let report = check_fleet_hardware_drift(&after, &hw);
    assert!(
        report.warnings.is_empty(),
        "unexpected drift after light reconfigure: {:?}",
        report.warnings
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_with_resources_flag_realigns_local_slots_and_preserves_remote_slots() {
    let dir = temp_state("update-resources-flag");
    let cfg_path = dir.join("config.json");
    let initial = json!({
        "runtime": "llamacpp",
        "profile": "llamacpp-single",
        "layout": {"id": "1", "name": "1 large model", "context": 32768, "examples": []},
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 6.0, "max_concurrency": 1},
            {"name": "worker-slot", "node": "worker-a", "role": "general", "memory_gib": 14.0, "max_concurrency": 1}
        ],
        "models": {}
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

    let argv: Vec<String> = [
        "--yes",
        "--resources",
        "light",
        "--no-rules",
        "--no-link",
        "--offline",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let hw = sample_hw(8, "llamacpp-single");
    let code = cmd_install_with_info(&argv, &dir, true, Some(hw.clone()));
    assert_eq!(code, 0);

    let after: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(after["resources"]["preset"], "light");
    let slots = after["slots"].as_array().expect("slots array");
    assert_eq!(slots.len(), 2);
    assert!((slots[0]["memory_gib"].as_f64().unwrap() - 4.0).abs() < 1e-9);
    assert_eq!(slots[1]["name"], "worker-slot");
    assert_eq!(slots[1]["node"], "worker-a");
    assert!((slots[1]["memory_gib"].as_f64().unwrap() - 14.0).abs() < 1e-9);

    let mut local_only = after.clone();
    local_only["slots"] = json!([slots[0].clone()]);
    let report = check_fleet_hardware_drift(&local_only, &hw);
    assert!(
        report.warnings.is_empty(),
        "unexpected drift after `update --resources light`: {:?}",
        report.warnings
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bin_only_installs_binary_links_and_stages_licenses_without_touching_config() {
    let dir = temp_state("bin-only");
    let bin_dir = dir.join("bin");
    let stage_dir = dir.join("stage");
    fs::create_dir_all(&stage_dir).unwrap();
    fs::write(stage_dir.join("LICENSE"), "AGPL-3.0-or-later\n").unwrap();
    fs::write(
        stage_dir.join("THIRD_PARTY_NOTICES.md"),
        "# Third-Party Notices\n",
    )
    .unwrap();
    fs::write(stage_dir.join("UNRELATED.txt"), "skip me\n").unwrap();

    // Update must reject --bin-only fail-closed.
    let bad_upd = vec!["--bin-only".to_string()];
    assert_eq!(cmd_install_with_info(&bad_upd, &dir, true, None), 2);
    // Missing flag value must fail closed with exit 2.
    let bad_val = vec!["--bin-only".into(), "--stage-licenses-from".into()];
    assert_eq!(cmd_install_with_info(&bad_val, &dir, false, None), 2);

    let argv = vec![
        "--bin-only".to_string(),
        "--bin-dir".to_string(),
        bin_dir.to_string_lossy().into_owned(),
        "--stage-licenses-from".to_string(),
        stage_dir.to_string_lossy().into_owned(),
    ];
    assert_eq!(cmd_install_with_info(&argv, &dir, false, None), 0);

    let exe = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    assert!(bin_dir.join(exe).is_file(), "gateway binary missing");
    for name in [
        "locaility",
        "locaility-node",
        "llm-use",
        "llm-ask",
        "llm-find",
        "locaility-mcp",
    ] {
        let link = bin_dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        let shim = bin_dir.join(format!("{name}.cmd"));
        assert!(link.exists() || shim.exists(), "missing launcher {name}");
    }
    assert_eq!(
        fs::read_to_string(dir.join("licenses/LICENSE")).unwrap(),
        "AGPL-3.0-or-later\n"
    );
    assert!(dir.join("licenses/THIRD_PARTY_NOTICES.md").is_file());
    assert!(!dir.join("licenses/UNRELATED.txt").exists());
    assert!(
        !dir.join("config.json").exists(),
        "--bin-only must not write config.json"
    );
    assert!(
        !dir.join("installed-version").exists(),
        "--bin-only must not write installed-version"
    );

    // `--bin-only --help` must exit 0 rather than failing as unknown option.
    let help_argv = vec!["--bin-only".to_string(), "--help".to_string()];
    assert_eq!(cmd_install_with_info(&help_argv, &dir, false, None), 0);

    // A non-empty directory colliding with a multi-call link name (`locaility`)
    // causes symlink/link creation to fail and MUST fail closed (non-zero exit), not exit 0!
    let blocked_bin = dir.join("blocked-bin");
    if cfg!(windows) {
        fs::create_dir_all(blocked_bin.join("locaility.exe").join("keep")).unwrap();
        fs::create_dir_all(blocked_bin.join("locaility.cmd").join("keep")).unwrap();
    } else {
        fs::create_dir_all(blocked_bin.join("locaility").join("keep")).unwrap();
    }
    let blocked_argv = vec![
        "--bin-only".to_string(),
        "--bin-dir".to_string(),
        blocked_bin.to_string_lossy().into_owned(),
    ];
    assert_ne!(
        cmd_install_with_info(&blocked_argv, &dir, false, None),
        0,
        "link_multicall_rust failure must fail closed with non-zero exit"
    );

    let _ = fs::remove_dir_all(&dir);
}
