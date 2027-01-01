// gateway/src/hardware/hardware_caps_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the per-node live hardware capability store and drift
//! evaluator in hardware_caps.rs.

use serde_json::json;

use crate::config::SlotConfig;
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::hardware_caps::{
    capability_from_info, evaluate_node_drift, node_live_device_budget_gib, parse_hardware_payload,
    DriftKind, NodeCapabilities,
};
use crate::resources::{preset, HardwareCapacityError};

fn dedicated() -> crate::resources::Reserves {
    preset("dedicated").expect("dedicated preset exists")
}

fn gpu(vram_mib: u64) -> GpuInfo {
    GpuInfo {
        vendor: "nvidia".to_string(),
        index: 0,
        name: "Test GPU".to_string(),
        vram_total_mib: vram_mib,
        vram_free_mib: vram_mib,
        unified: Some(false),
    }
}

fn full_payload(gpus: Vec<GpuInfo>, profile: &str, ram_gib: u64) -> serde_json::Value {
    json!({
        "os": "linux",
        "arch": "x86_64",
        "cpu": "Test CPU",
        "cpu_count": 8,
        "ram_total_bytes": ram_gib * GIB,
        "ram_available_bytes": ram_gib * GIB / 2,
        "disk_free_bytes": 100 * GIB,
        "profile": profile,
        "probed_at_ms": 1_700_000_000_000u64,
        "gpus": gpus,
        "gpu_count": gpus.len(),
    })
}

fn slot(name: &str, device: Option<&str>, memory_gib: f64) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        device: device.map(str::to_string),
        memory_gib,
        ..SlotConfig::default()
    }
}

fn verified_cap(
    gpus: Vec<GpuInfo>,
    profile: &str,
    ram_gib: u64,
) -> crate::hardware_caps::NodeCapability {
    let body = full_payload(gpus, profile, ram_gib);
    parse_hardware_payload("node1", &body).expect("full payload parses")
}

fn cap_error(
    need_gib: f64,
    live_total_gib: f64,
    reserve_gib: f64,
    device: &str,
) -> HardwareCapacityError {
    HardwareCapacityError {
        need_gib,
        live_total_gib,
        reserve_gib,
        device: device.to_string(),
        message: format!(
            "need {need_gib} GiB, live cap {live_total_gib} GiB minus {reserve_gib} GiB reserve"
        ),
    }
}

#[test]
fn parse_hardware_payload_rejects_non_object() {
    assert!(parse_hardware_payload("node1", &json!("nope")).is_err());
    assert!(parse_hardware_payload("node1", &json!([1, 2])).is_err());
}

#[test]
fn parse_hardware_payload_full_payload_is_verified() {
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    assert!(cap.verified);
    assert!(cap.missing_fields.is_empty());
    assert_eq!(cap.probed_at_ms, 1_700_000_000_000);
    assert_eq!(cap.info.probed_at_ms, 1_700_000_000_000);
    assert_eq!(cap.info.gpu_count, 1);
}

#[test]
fn parse_hardware_payload_recomputes_zero_gpu_count() {
    let mut body = full_payload(vec![gpu(8 * 1024)], "llamacpp-single", 16);
    body["gpu_count"] = json!(0);
    let cap = parse_hardware_payload("node1", &body).expect("parses");
    assert_eq!(cap.info.gpu_count, 1);
    // Non-accelerator vendors do not count toward the recomputed total.
    let mut body = full_payload(vec![gpu(8 * 1024)], "llamacpp-single", 16);
    body["gpus"] = json!([{"vendor": "llama", "vram_total_mib": 1024, "unified": false}]);
    body["gpu_count"] = json!(0);
    let cap = parse_hardware_payload("node1", &body).expect("parses");
    assert_eq!(cap.info.gpu_count, 0);
}

#[test]
fn parse_hardware_payload_stamps_missing_probe_time() {
    let mut body = full_payload(vec![], "llamacpp-single", 16);
    body["probed_at_ms"] = json!(0);
    let cap = parse_hardware_payload("node1", &body).expect("parses");
    assert!(cap.probed_at_ms > 0);
    assert_eq!(cap.info.probed_at_ms, cap.probed_at_ms);
}

#[test]
fn capability_from_info_marks_verified_and_missing() {
    let mut info: HardwareInfo = serde_json::from_value(full_payload(vec![gpu(1024)], "gpu", 16))
        .expect("payload fits HardwareInfo");
    info.probed_at_ms = 0;
    let cap = capability_from_info(info.clone());
    assert!(cap.verified);
    assert!(cap.probed_at_ms > 0);

    info.ram_total_bytes = 0;
    info.profile = String::new();
    let cap = capability_from_info(info);
    assert!(!cap.verified);
    assert_eq!(
        cap.missing_fields,
        vec!["ram_total_bytes".to_string(), "profile".to_string()]
    );
}

#[test]
fn upgrade_drift_detected_when_live_gpu_exceeds_configured() {
    // 24 GiB VRAM minus the 5% (>= 0.5 GiB) dedicated reserve = 22.8 GiB live.
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    let s = slot("slot1", Some("gpu"), 10.0);
    let warnings = evaluate_node_drift("node1", Some("llamacpp-single"), &[&s], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    let w = &warnings[0];
    assert_eq!(w.kind, DriftKind::Upgrade);
    assert_eq!(w.node, "node1");
    assert_eq!(w.slot.as_deref(), Some("slot1"));
    assert_eq!(w.configured_gib, Some(10.0));
    assert_eq!(w.live_budget_gib, Some(22.8));
    assert!(w.message.contains("slot1"));
    assert!(w.message.contains("locaility install --reconfigure"));
}

#[test]
fn downgrade_drift_detected_when_configured_exceeds_live_gpu() {
    // 10 GiB VRAM minus 0.5 GiB reserve = 9.5 GiB live; configured 20 GiB.
    let cap = verified_cap(vec![gpu(10 * 1024)], "llamacpp-single", 32);
    let s = slot("slot1", Some("gpu"), 20.0);
    let warnings = evaluate_node_drift("node1", Some("llamacpp-single"), &[&s], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].kind, DriftKind::Downgrade);
    assert_eq!(warnings[0].live_budget_gib, Some(9.5));
}

#[test]
fn downgrade_drift_when_gpu_removed_and_profile_is_cpu() {
    let cap = verified_cap(vec![], "cpu", 32);
    let s = slot("slot1", Some("gpu"), 20.0);
    let warnings = evaluate_node_drift("node1", None, &[&s], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    let w = &warnings[0];
    assert_eq!(w.kind, DriftKind::Downgrade);
    assert_eq!(w.live_budget_gib, Some(0.0));
    assert_eq!(w.configured_gib, Some(20.0));
}

#[test]
fn profile_drift_detected_against_live_profile() {
    let cap = verified_cap(vec![], "cpu", 32);
    let warnings = evaluate_node_drift("node1", Some("llamacpp-single"), &[], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    let w = &warnings[0];
    assert_eq!(w.kind, DriftKind::ProfileDrift);
    assert_eq!(w.configured_profile.as_deref(), Some("llamacpp-single"));
    assert_eq!(w.live_profile.as_deref(), Some("cpu"));
}

#[test]
fn no_drift_when_budgets_match() {
    // 24 GiB VRAM minus 1.2 GiB reserve = 22.8 live; two 11.4 slots match.
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    let s1 = slot("slot1", Some("gpu"), 11.4);
    let s2 = slot("slot2", Some("gpu"), 11.4);
    let warnings = evaluate_node_drift(
        "node1",
        Some("llamacpp-single"),
        &[&s1, &s2],
        &cap,
        &dedicated(),
    );
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
}

#[test]
fn older_worker_payload_is_unverified_and_falls_back() {
    // Mixed-version worker: only the legacy fields, no capability keys.
    let body = json!({
        "os": "linux",
        "arch": "x86_64",
        "cpu_count": 8,
        "gpus": [{"vendor": "nvidia", "vram_total_mib": 24576, "unified": false}],
        "gpu_count": 1
    });
    let cap = parse_hardware_payload("node1", &body).expect("older payload still parses");
    assert!(!cap.verified);
    assert_eq!(
        cap.missing_fields,
        vec![
            "ram_total_bytes".to_string(),
            "ram_available_bytes".to_string(),
            "disk_free_bytes".to_string(),
            "profile".to_string(),
            "probed_at_ms".to_string(),
        ]
    );
    assert_eq!(cap.info.cpu_count, 8);

    let s = slot("slot1", Some("gpu"), 10.0);
    let warnings = evaluate_node_drift("node1", None, &[&s], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].kind, DriftKind::Unverified);
    assert!(warnings[0]
        .message
        .contains("ram_total_bytes, ram_available_bytes, disk_free_bytes, profile, probed_at_ms"));

    // The store must fall back to the configured budget for unverified nodes.
    let store = NodeCapabilities::new();
    store.update("node1", cap);
    assert_eq!(
        store.effective_slot_memory_gib("node1", "gpu", 10.0, 1, &dedicated()),
        10.0
    );
}

#[test]
fn effective_slot_memory_gib_tracks_live_capacity() {
    let store = NodeCapabilities::new();
    // 24 GiB VRAM minus 1.2 GiB reserve = 22.8 live; two GPU slots split it.
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    store.update("node1", cap);
    assert_eq!(
        store.effective_slot_memory_gib("node1", "gpu", 10.0, 2, &dedicated()),
        11.4
    );
    assert_eq!(
        store.effective_slot_memory_gib("node1", "gpu", 10.0, 1, &dedicated()),
        22.8
    );
    // CPU: 32 GiB RAM minus 1.6 GiB reserve = 30.4 live.
    assert_eq!(
        store.effective_slot_memory_gib("node1", "cpu", 8.0, 1, &dedicated()),
        30.4
    );
    // Unprobed node keeps its configured value.
    assert_eq!(
        store.effective_slot_memory_gib("node2", "gpu", 10.0, 1, &dedicated()),
        10.0
    );
}

#[test]
fn effective_slot_memory_gib_covers_upgrade_and_downgrade() {
    let store = NodeCapabilities::new();
    // Downgrade: GPU dropped to 8 GiB, configured 20 GiB slot shrinks to live.
    let down = verified_cap(vec![gpu(8 * 1024)], "llamacpp-single", 32);
    store.update("node1", down);
    assert_eq!(
        store.effective_slot_memory_gib("node1", "gpu", 20.0, 1, &dedicated()),
        7.5
    );
    // Upgrade: bigger GPU widens the slot beyond the configured value
    // (48 GiB minus 2.4 GiB reserve = 45.6 live).
    let up = verified_cap(vec![gpu(48 * 1024)], "llamacpp-single", 32);
    store.update("node1", up);
    assert_eq!(
        store.effective_slot_memory_gib("node1", "gpu", 10.0, 1, &dedicated()),
        45.6
    );
}

#[test]
fn node_live_device_budget_gib_edge_cases() {
    let res = dedicated();
    let mut info: HardwareInfo =
        serde_json::from_value(full_payload(vec![], "gpu", 32)).expect("payload fits");
    // GPU requested but no GPU data and profile is not "cpu": unknown.
    assert_eq!(node_live_device_budget_gib(&info, "gpu", &res), None);
    info.profile = "cpu".to_string();
    assert_eq!(node_live_device_budget_gib(&info, "gpu", &res), Some(0.0));
    // CPU requested but RAM total unknown: unknown.
    info.ram_total_bytes = 0;
    assert_eq!(node_live_device_budget_gib(&info, "cpu", &res), None);
}

#[test]
fn capacity_failure_records_blocks_and_clears_on_verified_update() {
    let store = NodeCapabilities::new();
    store.record_capacity_failure("node1", &cap_error(20.0, 16.0, 2.0, "vram"));
    assert!(store.is_node_capacity_blocked("node1"));
    // need >= failed need blocks; need above max fit (14.0) blocks; smaller fits.
    assert!(store.is_blocked_for("node1", "gpu", 20.0));
    assert!(store.is_blocked_for("node1", "gpu", 15.0));
    assert!(!store.is_blocked_for("node1", "gpu", 10.0));
    // A VRAM block does not apply to a CPU slot.
    assert!(!store.is_blocked_for("node1", "cpu", 30.0));

    // An unverified update must NOT clear the block: the node may simply have
    // lost its capability report.
    let legacy = parse_hardware_payload(
        "node1",
        &json!({"os": "linux", "arch": "x86_64", "cpu_count": 4}),
    )
    .expect("parses");
    assert!(!legacy.verified);
    store.update("node1", legacy);
    assert!(store.is_node_capacity_blocked("node1"));

    // A fresh verified capability supersedes the stale block.
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    store.update("node1", cap);
    assert!(!store.is_node_capacity_blocked("node1"));
    assert!(!store.is_blocked_for("node1", "gpu", 20.0));
}

#[test]
fn capacity_block_with_no_sizes_blocks_everything() {
    let store = NodeCapabilities::new();
    store.record_capacity_failure("node1", &cap_error(0.0, 0.0, 0.0, "ram"));
    assert!(store.is_blocked_for("node1", "gpu", 1.0));
    assert!(store.is_blocked_for("node1", "cpu", 1.0));
}

#[test]
fn prune_keeps_local_and_known_nodes() {
    let store = NodeCapabilities::new();
    for node in ["local", "node1", "node2"] {
        store.update(node, verified_cap(vec![], "cpu", 16));
    }
    let keep = vec!["node1".to_string()];
    store.prune(&keep);
    assert!(store.get("local").is_some());
    assert!(store.get("node1").is_some());
    assert!(store.get("node2").is_none());
}

#[test]
fn log_drift_if_changed_deduplicates_identical_signatures() {
    let store = NodeCapabilities::new();
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    let s = slot("slot1", Some("gpu"), 10.0);
    let warnings = evaluate_node_drift("node1", Some("llamacpp-single"), &[&s], &cap, &dedicated());
    assert_eq!(warnings.len(), 1);
    // First observation logs; repeats of the same signature do not.
    assert!(store.log_drift_if_changed("node1", &warnings));
    assert!(!store.log_drift_if_changed("node1", &warnings));
    assert!(!store.log_drift_if_changed("node1", &warnings));
    // A changed warning set logs again, and other nodes are independent.
    let none = Vec::new();
    assert!(store.log_drift_if_changed("node1", &none));
    assert!(store.log_drift_if_changed("node2", &warnings));
}

#[test]
fn summary_json_reports_capability_and_drift() {
    let store = NodeCapabilities::new();
    assert!(store
        .summary_json("node1", None, &[], &dedicated())
        .is_none());
    let cap = verified_cap(vec![gpu(24 * 1024)], "llamacpp-single", 32);
    store.update("node1", cap);
    let s = slot("slot1", Some("gpu"), 10.0);
    let summary = store
        .summary_json("node1", Some("llamacpp-single"), &[&s], &dedicated())
        .expect("stored capability produces a summary");
    assert_eq!(summary["verified"], json!(true));
    assert_eq!(summary["profile"], json!("llamacpp-single"));
    assert_eq!(summary["gpu_count"], json!(1));
    assert_eq!(summary["capacity_blocked"], json!(false));
    assert_eq!(summary["drift"].as_array().map(Vec::len), Some(1));
    assert_eq!(summary["drift"][0]["kind"], json!("upgrade"));
}

#[test]
fn downgrade_drift_caused_by_reserve_preset_explains_reserve_instead_of_hardware_loss() {
    // 8 GiB VRAM minus the 4.0 GiB 'light' reserve = 4.0 GiB live; configured 6.0.
    let cap = verified_cap(vec![gpu(8 * 1024)], "llamacpp-single", 32);
    let s = slot("worker-gpu", Some("gpu"), 6.0);
    let light = preset("light").expect("light preset exists");
    let warnings = evaluate_node_drift("node1", Some("llamacpp-single"), &[&s], &cap, &light);
    assert_eq!(warnings.len(), 1);
    let w = &warnings[0];
    assert_eq!(w.kind, DriftKind::Downgrade);
    assert_eq!(w.live_budget_gib, Some(4.0));
    assert!(w.message.contains("8.0 GiB total"), "{}", w.message);
    assert!(w.message.contains("4.0 GiB"), "{}", w.message);
    assert!(w.message.contains("'light' reserve"), "{}", w.message);
    assert!(w.message.contains("resources.preset"), "{}", w.message);
    assert!(
        !w.message.contains("restore the hardware"),
        "reserve-driven downgrade must not blame hardware: {}",
        w.message
    );
}

#[test]
fn cpu_capacity_failure_blocks_cpu_slot_without_blocking_gpu_or_nvme() {
    let store = NodeCapabilities::new();
    store.record_capacity_failure("local", &cap_error(32.5, 30.2, 4.5, "cpu"));
    assert!(store.is_node_capacity_blocked("local"));
    assert!(store.is_blocked_for("local", "cpu", 32.5));
    assert!(store.is_blocked_for("local", "cpu", 26.0));
    assert!(!store.is_blocked_for("local", "cpu", 25.0));
    assert!(!store.is_blocked_for("local", "gpu", 32.5));
    assert!(!store.is_blocked_for("local", "nvme", 32.5));

    // Recording an independent VRAM block on the same node must preserve both blocks.
    store.record_capacity_failure("local", &cap_error(20.0, 16.0, 2.0, "vram"));
    assert!(store.is_blocked_for("local", "cpu", 32.5));
    assert!(store.is_blocked_for("local", "gpu", 20.0));
    assert!(!store.is_blocked_for("local", "nvme", 32.5));
}

#[test]
fn nvme_zero_need_suitability_failure_blocks_nvme_without_blocking_gpu_or_cpu() {
    let store = NodeCapabilities::new();
    store.record_capacity_failure("local", &cap_error(0.0, 500.0, 0.0, "nvme"));
    assert!(store.is_blocked_for("local", "nvme", 32.5));
    assert!(!store.is_blocked_for("local", "gpu", 32.5));
    assert!(!store.is_blocked_for("local", "cpu", 32.5));
}

#[test]
fn fits_model_live_honors_device_scoped_capacity_blocks_even_for_disk_offload() {
    use std::sync::{Arc, RwLock};
    let cfg = crate::config::Config::from_value(&json!({
        "runtime": "llamacpp",
        "slots": [
            {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 22.0},
            {"name": "local-cpu", "node": "local", "device": "cpu", "execution_mode": "cpu", "memory_gib": 25.7},
            {"name": "local-nvme", "node": "local", "device": "nvme", "execution_mode": "nvme", "memory_gib": 0.0}
        ],
        "models": {
            "qwen4": {
                "source": "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                "allow_disk_offload": true,
                "memory_gib": 32.5,
                "pin": "node:local"
            }
        }
    }))
    .expect("valid config");
    let shared_cfg = Arc::new(RwLock::new(cfg.clone()));
    let sched = crate::scheduler::Scheduler::new(shared_cfg, crate::controller::Controller::Static);
    let caps = sched.node_capabilities();
    {
        let st = sched.inner.state.lock().expect("state lock");
        assert!(crate::hardware_caps::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[0],
            "qwen4"
        ));
        assert!(crate::hardware_caps::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[1],
            "qwen4"
        ));
        assert!(crate::hardware_caps::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[2],
            "qwen4"
        ));
    }

    // Recording a CPU capacity block excludes only local-cpu while allowing failover
    // to local-gpu and local-nvme (never re-selecting local-cpu in an infinite spin).
    caps.record_capacity_failure("local", &cap_error(32.5, 30.2, 4.5, "cpu"));
    {
        let st = sched.inner.state.lock().expect("state lock");
        assert!(crate::hardware_caps::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[0],
            "qwen4"
        ));
        assert!(
            !crate::hardware_caps::fits_model_live(&cfg, &caps, &st, &st.slots[1], "qwen4"),
            "recorded CPU capacity failure must block local-cpu even when allow_disk_offload is true"
        );
        assert!(crate::hardware_caps::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[2],
            "qwen4"
        ));
        assert!(crate::hardware_caps::has_other_fitting_slot(
            &cfg, &caps, &st, "qwen4", 1
        ));
    }

    // Once gpu and nvme also record permanent capacity blocks, no fitting slot remains.
    caps.record_capacity_failure("local", &cap_error(0.0, 500.0, 0.0, "nvme"));
    caps.record_capacity_failure("local", &cap_error(32.5, 22.0, 2.0, "vram"));
    let st = sched.inner.state.lock().expect("state lock");
    assert!(!crate::hardware_caps::fits_model_live(
        &cfg,
        &caps,
        &st,
        &st.slots[0],
        "qwen4"
    ));
    assert!(!crate::hardware_caps::fits_model_live(
        &cfg,
        &caps,
        &st,
        &st.slots[2],
        "qwen4"
    ));
    assert!(!crate::hardware_caps::has_other_fitting_slot(
        &cfg, &caps, &st, "qwen4", 1
    ));
}
