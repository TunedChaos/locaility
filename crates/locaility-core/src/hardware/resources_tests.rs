// crates/locaility-core/src/hardware/resources_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for crate::resources, split out of resources.rs to keep that file
//! under the 750-line limit. Wired in via #[path = "resources_tests.rs"].
//!
//! Issue #60 tests use a LOCAILITY_HARDWARE_JSON fixture (16 GiB total,
//! 10 GiB free, "cpu" profile) so the live RAM probe is deterministic on
//! every OS: shared-preset RAM reserve is max(16 * 0.15, 2.0) = 2.4 GiB.

use super::*;
use serde_json::json;

const HW_JSON: &str = r#"{"os": "linux", "arch": "x86_64", "profile": "cpu", "ram_total_bytes": 17179869184, "ram_available_bytes": 10737418240}"#;

#[test]
fn shared_matches_historical_defaults() {
    let r = from_config(&json!({}));
    assert_eq!(r.preset, "shared");
    assert!((r.ram.gib(24.0) - 3.6).abs() < 1e-9);
    assert!((r.ram.gib(8.0) - 2.0).abs() < 1e-9);
    assert_eq!(r.disk_gib(100.0), 20.0);
    assert_eq!(r.disk_gib(500.0), 50.0);
}

#[test]
fn presets_and_overrides() {
    let d = from_config(&json!({"resources": {"preset": "dedicated"}}));
    assert!((d.ram.gib(24.0) - 1.2).abs() < 1e-9);
    let l = from_config(&json!({"resources": {"preset": "light"}}));
    assert_eq!(l.cpu_threads, 2);
    let o = from_config(&json!({"resources": {
        "preset": "shared", "reserved_vram": "10%", "reserved_ram": 3,
        "reserved_disk": {"fraction": 0.05, "min_gib": 10}, "reserved_cpu_threads": 4}}));
    assert!((o.vram.gib(20.0) - 2.0).abs() < 1e-9);
    assert!((o.ram.gib(64.0) - 3.0).abs() < 1e-9);
    assert_eq!(o.disk_gib(100.0), 10.0);
    assert_eq!(o.cpu_threads, 4);
}

#[test]
fn skip_env_disables_check() {
    let _lock = crate::kit::test_env::lock_env();
    let _g = crate::kit::test_env::EnvGuard::set("LOCAILITY_SKIP_RESERVE_CHECK", "1");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-test");
    assert!(super::check_load(&dir, Some(1e9)).is_ok());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn load_queue_timeout_s_reads_config() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-timeout-test");
    // No config at all: no override, the caller default applies.
    assert_eq!(super::load_queue_timeout_s(&dir), None);
    std::fs::write(
        dir.join("config.json"),
        r#"{"resources": {"load_queue_timeout_s": 42.5}}"#,
    )
    .unwrap();
    assert_eq!(super::load_queue_timeout_s(&dir), Some(42.5));
    // A JSON integer is a valid number of seconds; 0 means refuse at once.
    std::fs::write(
        dir.join("config.json"),
        r#"{"resources": {"load_queue_timeout_s": 0}}"#,
    )
    .unwrap();
    assert_eq!(super::load_queue_timeout_s(&dir), Some(0.0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn load_queue_timeout_s_missing_or_invalid() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-timeout-test2");
    std::fs::write(
        dir.join("config.json"),
        r#"{"gateway": {"queue_timeout_s": 600}}"#,
    )
    .unwrap();
    assert_eq!(super::load_queue_timeout_s(&dir), None);
    std::fs::write(
        dir.join("config.json"),
        r#"{"resources": {"load_queue_timeout_s": "soon"}}"#,
    )
    .unwrap();
    assert_eq!(super::load_queue_timeout_s(&dir), None);
    std::fs::remove_dir_all(&dir).ok();
}

/// Inject a fixed process list plus the issue #60 hardware fixture, and make
/// sure the skip-reserve env is off, so the app-guard and live-RAM paths of
/// check_load/snapshot are deterministic on every OS. Returns the guards in
/// lock-first order so the env vars are restored before the lock is released
/// (locals drop in reverse declaration order).
fn app_test_env(
    procs: &str,
) -> (
    std::sync::MutexGuard<'static, ()>,
    crate::kit::test_env::EnvGuard,
    crate::kit::test_env::EnvGuard,
    crate::kit::test_env::EnvGuard,
) {
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
    let lock = lock_env();
    let procs_guard = EnvGuard::set("LOCAILITY_TEST_PROCESSES", procs);
    let skip = EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");
    let dir = unique_temp_dir("locaility-hw-fixture");
    std::fs::write(dir.join("hw.json"), HW_JSON).unwrap();
    let hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", dir.join("hw.json"));
    (lock, procs_guard, skip, hw)
}

#[test]
fn check_load_app_guard_reason() {
    let (_l, _p, _s, _h) =
        app_test_env(r#"[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":3.0}]"#);
    let dir = crate::kit::test_env::unique_temp_dir("locaility-appguard-test");
    // A need no machine can satisfy: the RAM check must fail as a permanent
    // hardware capacity error and name the app guard.
    let err = super::check_load(&dir, Some(1e9)).expect_err("1e9 GiB never fits");
    assert!(
        err.contains("app guard: blender (active"),
        "unexpected: {err}"
    );
    assert!(err.contains("held by apps"), "unexpected: {err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn check_load_no_apps_keeps_plain_message() {
    let (_l, _p, _s, _h) = app_test_env("[]");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-appguard-test2");
    let err = super::check_load(&dir, Some(1e9)).expect_err("1e9 GiB never fits");
    assert!(err.contains("resource reserve"), "unexpected: {err}");
    assert!(!err.contains("app guard"), "unexpected: {err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Issue #60: with the 16 GiB fixture, a 10 GiB load fits the total minus the
/// 2.4 GiB reserve but not the 10 GiB currently free, so the check reports
/// transient contention (queueable), not a capacity error.
#[test]
fn transient_contention_is_not_a_capacity_error() {
    let (_l, _p, _s, _h) = app_test_env("[]");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-transient-test");
    match super::check_load_classified(&dir, Some(10.0), "cpu") {
        Err(LoadCheckError::TransientContention(msg)) => {
            assert!(msg.contains("resource reserve"), "unexpected: {msg}");
            assert!(msg.contains("10.0 GiB free"), "unexpected: {msg}");
        }
        other => panic!("expected transient contention, got {other:?}"),
    }
    // check_physical_capacity must NOT fail fast on transient contention.
    assert!(super::check_physical_capacity(&dir, Some(10.0), "cpu").is_ok());
    std::fs::remove_dir_all(&dir).ok();
}

/// Issue #60: a load bigger than the machine total minus the reserve is a
/// permanent hardware capacity error, reported with the capacity payload.
#[test]
fn over_total_need_is_hardware_capacity() {
    let (_l, _p, _s, _h) = app_test_env("[]");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-capacity-test");
    match super::check_load_classified(&dir, Some(15.0), "cpu") {
        Err(LoadCheckError::HardwareCapacity(cap)) => {
            assert!((cap.need_gib - 15.0).abs() < 1e-9);
            assert!((cap.live_total_gib - 16.0).abs() < 1e-9);
            assert!((cap.reserve_gib - 2.4).abs() < 1e-9);
            assert_eq!(cap.device, "cpu");
            assert!(cap.message.contains("resource reserve"), "{}", cap.message);
            assert!(cap.message.contains("15.0 GiB RAM"), "{}", cap.message);
        }
        other => panic!("expected hardware capacity, got {other:?}"),
    }
    // check_physical_capacity fails fast on the same condition.
    assert!(super::check_physical_capacity(&dir, Some(15.0), "cpu").is_err());
    std::fs::remove_dir_all(&dir).ok();
}

/// Issue #60 classify boundaries: need exactly at live_total - reserve is not
/// a capacity error, need exactly at live_free - reserve (no app-hold) still
/// passes, and anything above the limit is a capacity error.
#[test]
fn classify_boundaries() {
    // Fixture: total 16, free 10, shared reserve 2.4, limit 13.6.
    let (total, free) = (16.0, 10.0);
    let reserve = 2.4;
    // need == limit: transient (free is short), never HardwareCapacity.
    match super::classify_memory_check(13.6, 0.0, total, free, reserve, "shared", "RAM", "", "cpu")
    {
        Err(LoadCheckError::TransientContention(_)) => {}
        other => panic!("expected transient at the limit, got {other:?}"),
    }
    // need == free - reserve with no app hold: exactly at the reserve edge,
    // float epsilon keeps this a pass.
    assert!(super::classify_memory_check(
        7.6, 0.0, total, free, reserve, "shared", "RAM", "", "cpu"
    )
    .is_ok());
    // A hair above the limit is a capacity error.
    assert!(matches!(
        super::classify_memory_check(
            13.6 + 1e-6,
            0.0,
            total,
            free,
            reserve,
            "shared",
            "RAM",
            "",
            "cpu"
        ),
        Err(LoadCheckError::HardwareCapacity(_))
    ));
}

/// Issue #60: an Apple unified-memory GPU counts toward the VRAM check and
/// its errors are labeled "unified memory". The fixture gives the Apple GPU
/// 12 GiB total / 5 GiB free; shared VRAM reserve is max(12 * 0.15, 2.0) =
/// 2.0 GiB.
#[test]
fn apple_unified_memory_capacity_and_transient() {
    let _lock = crate::kit::test_env::lock_env();
    let _procs = crate::kit::test_env::EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
    let _skip = crate::kit::test_env::EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-apple-test");
    let hw_json = r#"{"os": "darwin", "arch": "arm64", "profile": "mlx-single", "ram_total_bytes": 34359738368, "ram_available_bytes": 17179869184, "gpus": [{"vendor": "apple", "index": 0, "name": "Apple M3 Max", "vram_total_mib": 12288, "vram_free_mib": 5120, "unified": true}]}"#;
    std::fs::write(dir.join("hw.json"), hw_json).unwrap();
    let _hw = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", dir.join("hw.json"));

    // 4 GiB load: fits total minus reserve, but 5 - 4 = 1 GiB < 2.0 reserve.
    match super::check_load_classified(&dir, Some(4.0), "gpu") {
        Err(LoadCheckError::TransientContention(msg)) => {
            assert!(msg.contains("unified memory"), "unexpected: {msg}");
        }
        other => panic!("expected unified-memory transient, got {other:?}"),
    }
    // 11 GiB load: exceeds 12 - 2.0 = 10.0 GiB limit, permanent capacity error.
    match super::check_load_classified(&dir, Some(11.0), "gpu") {
        Err(LoadCheckError::HardwareCapacity(cap)) => {
            assert!(cap.message.contains("unified memory"), "{}", cap.message);
            assert!((cap.reserve_gib - 2.0).abs() < 1e-9);
        }
        other => panic!("expected unified-memory capacity error, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn snapshot_reports_preset_and_apps() {
    let (_l, _p, _s, _h) =
        app_test_env(r#"[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":3.0}]"#);
    let dir = crate::kit::test_env::unique_temp_dir("locaility-appguard-test3");
    std::fs::write(
        dir.join("config.json"),
        r#"{"resources": {"preset": "dedicated"}}"#,
    )
    .unwrap();
    let snap = super::snapshot(&dir);
    assert_eq!(snap["preset"], "dedicated");
    let app = &snap["app_assessment"];
    assert_eq!(app["app_aware"], true);
    assert_eq!(app["extra_ram_gib"], 4.0);
    assert_eq!(app["extra_vram_gib"], 2.0);
    assert_eq!(app["max_slots_cap"], 1);
    assert_eq!(app["defer_heavy_jobs"], false);
    assert!(
        app["reason"].as_str().unwrap().contains("blender (active"),
        "unexpected: {:?}",
        app["reason"]
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn snapshot_gui_export_defers_heavy_jobs() {
    let (_l, _p, _s, _h) = app_test_env(
        r#"[{"pid":1,"name":"blender","cmdline":"blender --export-film out.mp4","rss_gib":6.0}]"#,
    );
    let dir = crate::kit::test_env::unique_temp_dir("locaility-appguard-test4");
    let snap = super::snapshot(&dir);
    let app = &snap["app_assessment"];
    assert_eq!(app["defer_heavy_jobs"], true);
    assert_eq!(app["max_slots_cap"], 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn snapshot_idle_without_apps() {
    let (_l, _p, _s, _h) = app_test_env("[]");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-appguard-test5");
    let snap = super::snapshot(&dir);
    let app = &snap["app_assessment"];
    assert!(app["reason"].is_null());
    assert_eq!(app["extra_ram_gib"], 0.0);
    assert_eq!(app["extra_vram_gib"], 0.0);
    assert!(app["max_slots_cap"].is_null());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn discrete_gpu_vram_load_does_not_double_charge_system_ram() {
    let _lock = crate::kit::test_env::lock_env();
    let _procs = crate::kit::test_env::EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
    let _skip = crate::kit::test_env::EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-discrete-gpu-test");
    // 32 GiB total RAM (12 GiB free -> shared RAM reserve 4.8 GiB) + 24 GiB discrete GPU (23.5 GiB free VRAM -> shared VRAM reserve 3.6 GiB).
    let hw_json = r#"{"os": "linux", "arch": "x86_64", "profile": "llamacpp-single", "ram_total_bytes": 34359738368, "ram_available_bytes": 12884901888, "gpus": [{"vendor": "amd", "index": 0, "name": "AMD Radeon RX 7900 XTX", "vram_total_mib": 24576, "vram_free_mib": 24064, "unified": false}]}"#;
    std::fs::write(dir.join("hw.json"), hw_json).unwrap();
    let _hw = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", dir.join("hw.json"));

    // 18.5 GiB pure discrete-GPU load fits 23.5 GiB free VRAM (leaving 5.0 >= 3.6 GiB reserve)
    // and host staging overhead fits 12.0 GiB free system RAM (leaving >= 4.8 GiB reserve).
    assert_eq!(
        super::check_load_classified(&dir, Some(18.5), "gpu"),
        Ok(())
    );
    // 21.0 GiB pure discrete-GPU load exceeds 24.0 - 3.6 = 20.4 GiB discrete VRAM limit.
    match super::check_load_classified(&dir, Some(21.0), "gpu") {
        Err(LoadCheckError::HardwareCapacity(cap)) => {
            assert!(cap.message.contains("VRAM"), "{}", cap.message);
        }
        other => panic!("expected discrete VRAM capacity error, got {other:?}"),
    }
    // 18.5 GiB CPU load on the same host still checks full 18.5 GiB against 12.0 GiB free RAM.
    assert!(matches!(
        super::check_load_classified(&dir, Some(18.5), "cpu"),
        Err(LoadCheckError::TransientContention(_))
    ));
    std::fs::remove_dir_all(&dir).ok();
}
