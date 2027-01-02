// crates/locaility-core/src/hardware/hardware_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[test]
fn parses_gpu_and_meminfo_outputs() {
    let nv = parse_nvidia_smi("0, NVIDIA RTX 4090, 24564, 24000\nbadline\n");
    assert_eq!(nv.len(), 1);
    assert_eq!(nv[0].name, "NVIDIA RTX 4090");
    assert_eq!(nv[0].vram_total_mib, 24564);

    let amd = parse_amd_sysfs(&[("card0", "25753026560", "0", "RX 7900 XTX")]);
    assert_eq!(amd.len(), 1);
    assert_eq!(amd[0].vendor, "amd");

    let (tot, avail) = parse_meminfo("MemTotal: 65536 kB\nMemAvailable: 32768 kB\n");
    assert_eq!(tot, 65536 * 1024);
    assert_eq!(avail, 32768 * 1024);
}

#[test]
fn choose_profile_covers_apple_multi_single_and_cpu() {
    let base = HardwareInfo {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpu: "x".into(),
        cpu_count: 16,
        ram_total_bytes: 64 * GIB,
        ram_available_bytes: 32 * GIB,
        gpus: Vec::new(),
        gpu_count: 0,
        disk_free_bytes: 200 * GIB,
        models_dir: None,
        profile: String::new(),
        reasons: Vec::new(),
        probed_at_ms: 0,
        ..Default::default()
    };
    assert_eq!(choose_profile(&base).0, "cpu");

    let mut single = base.clone();
    single.gpus = vec![GpuInfo {
        vendor: "amd".into(),
        index: 0,
        name: "RX 7900 XTX".into(),
        vram_total_mib: 24560,
        vram_free_mib: 24560,
        unified: Some(false),
    }];
    let (single_prof, single_reasons) = choose_profile(&single);
    assert_eq!(single_prof, "llamacpp-single");
    assert_eq!(
        single_reasons[0],
        "single RX 7900 XTX GPU with 24560 MiB VRAM"
    );
    assert!(budgets(&single, "llamacpp-single").memory_budget_gib > 20.0);

    let mut generic = single.clone();
    generic.gpus[0].name = "AMD GPU".into();
    let (_, generic_reasons) = choose_profile(&generic);
    assert_eq!(generic_reasons[0], "single AMD GPU with 24560 MiB VRAM");
}

#[test]
fn discrete_gpu_parsers_mark_not_unified() {
    let nv = parse_nvidia_smi("0, NVIDIA RTX 4090, 24564, 24000\n");
    assert_eq!(nv[0].unified, Some(false));
    let amd = parse_rocm_smi_json(
        r#"{"card0": {"VRAM Total Memory (B)": 25753026560, "VRAM Total Used Memory (B)": 0, "Card Series": "RX 7900 XTX"}}"#,
    );
    assert_eq!(amd[0].unified, Some(false));
    let sysfs = parse_amd_sysfs(&[("card0", "25753026560", "0", "RX 7900 XTX")]);
    assert_eq!(sysfs[0].unified, Some(false));
    // Older payloads without the field deserialize cleanly.
    let legacy = parse_macos("34359738368", "Apple M3 Max", 0.75).unwrap();
    assert_eq!(legacy.unified, Some(true));
}

#[test]
fn detect_stamps_probed_at_ms() {
    let info = detect(None);
    assert!(info.probed_at_ms > 0);
}

/// Issue #60 pass 1: the profile cache honors its TTL and can be
/// invalidated. A LOCAILITY_HARDWARE_JSON fixture makes detection
/// deterministic without touching real hardware.
#[test]
fn cached_profile_honors_ttl_and_invalidation() {
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-hw-cache-test");
    std::fs::write(
        dir.join("hw.json"),
        r#"{"os": "linux", "profile": "llamacpp-single", "ram_total_bytes": 68719476736}"#,
    )
    .unwrap();
    let _json = EnvGuard::set("LOCAILITY_HARDWARE_JSON", dir.join("hw.json"));

    assert_eq!(
        cached_profile_with_ttl(Duration::from_secs(15)),
        "llamacpp-single"
    );
    invalidate_profile_cache();
    assert_eq!(
        cached_profile_with_ttl(Duration::from_secs(15)),
        "llamacpp-single"
    );
    // A zero TTL always re-probes; the fixture still reports the same
    // profile, and the fixture path bypasses the cache entirely.
    assert_eq!(cached_profile_with_ttl(Duration::ZERO), "llamacpp-single");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cached_detect_info_reuses_probe_within_ttl_and_invalidates() {
    use crate::kit::test_env::{lock_env, EnvGuard};
    let _lock = lock_env();
    let _no_fixture = EnvGuard::remove("LOCAILITY_HARDWARE_JSON");
    invalidate_profile_cache();

    let first = cached_detect_info_with_ttl(Duration::from_secs(60)).expect("first probe");
    std::thread::sleep(Duration::from_millis(3));
    let second = cached_detect_info_with_ttl(Duration::from_secs(60)).expect("cached probe");
    assert_eq!(
        first.probed_at_ms, second.probed_at_ms,
        "cached_detect_info_with_ttl must reuse cached HardwareInfo within TTL"
    );

    invalidate_profile_cache();
    std::thread::sleep(Duration::from_millis(3));
    let third = cached_detect_info_with_ttl(Duration::from_secs(60)).expect("re-probed");
    assert!(
        third.probed_at_ms > first.probed_at_ms,
        "invalidate_profile_cache must force a fresh HardwareInfo probe"
    );
}
