// crates/locaility-server/src/runtime/thrash_guard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Drive-suitability enforcement, opportunistic cgroup/ionice pagecache
//! sandboxing, and live swap-spike circuit breaking for `nvme` streamed slots.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::config::{Config, ModelSpec, SlotConfig};
use crate::hardware::GIB;
use crate::hardware_storage::{probe_storage_volume, StorageTier, StorageVolumeInfo};
use crate::resources::HardwareCapacityError;
use crate::runtime::engines::resolve_storage_pool;
use crate::runtime::proc::pid_alive;
use crate::runtime::{hf_hub_dir, stop_pid, which};

pub const DEFAULT_MIN_NVME_READ_MB_S: f64 = 400.0;

/// Validate that a storage volume is suitable for `nvme` weight streaming.
/// Rotational HDDs and volumes below `min_read_mb_s` fail fast with HTTP `413`
/// (`HardwareCapacityError`) unless `allow_rotational` or `LOCAILITY_ALLOW_SLOW_DISK=1` is set.
pub fn check_nvme_drive_suitability(
    vol: &StorageVolumeInfo,
    allow_rotational: bool,
    min_read_mb_s: f64,
) -> Result<(), HardwareCapacityError> {
    if std::env::var_os("LOCAILITY_ALLOW_SLOW_DISK").is_some()
        || std::env::var_os("LOCAILITY_SKIP_RESERVE_CHECK").is_some()
    {
        return Ok(());
    }
    if vol.rotational && !allow_rotational {
        return Err(HardwareCapacityError {
            need_gib: 0.0,
            live_total_gib: vol.free_bytes as f64 / (GIB as f64),
            reserve_gib: 0.0,
            device: "nvme".to_string(),
            message: format!(
                "nvme thrash guard: path '{}' resides on rotational HDD '{}' (~{:.0} MB/s); \
                 move weights to an NVMe SSD storage_pool or set allow_rotational: true",
                vol.path, vol.device, vol.est_read_mb_s
            ),
        });
    }
    if !allow_rotational && vol.tier != StorageTier::Unknown && vol.est_read_mb_s < min_read_mb_s {
        return Err(HardwareCapacityError {
            need_gib: 0.0,
            live_total_gib: vol.free_bytes as f64 / (GIB as f64),
            reserve_gib: 0.0,
            device: "nvme".to_string(),
            message: format!(
                "nvme thrash guard: storage '{}' ({}, ~{:.0} MB/s) is below minimum {:.0} MB/s \
                 required for drive-streamed inference",
                vol.path, vol.tier, vol.est_read_mb_s, min_read_mb_s
            ),
        });
    }
    Ok(())
}

/// Probe and validate the target storage volume for an `nvme` load, returning
/// `(drive_id, max_concurrent_streams)` for per-drive I/O lane serialization.
pub fn validate_and_resolve_nvme_lane(
    cfg: &Config,
    slot: Option<&SlotConfig>,
    model: &ModelSpec,
) -> Result<(String, usize), HardwareCapacityError> {
    if let Some((pool_name, pool_cfg, pool_path)) = resolve_storage_pool(cfg, slot, model) {
        let mut vol = probe_storage_volume(&pool_path);
        if let Some(ov) = pool_cfg
            .tier_override
            .as_deref()
            .and_then(StorageTier::parse)
        {
            vol.tier = ov;
            vol.rotational = ov.is_rotational();
            vol.est_read_mb_s = ov.default_read_mb_s();
        }
        let min_mb = pool_cfg
            .min_read_mb_s
            .unwrap_or(DEFAULT_MIN_NVME_READ_MB_S)
            .max(50.0);
        check_nvme_drive_suitability(&vol, pool_cfg.allow_rotational, min_mb)?;
        let drive_id = if !vol.device.is_empty() {
            vol.device
        } else {
            format!("pool:{pool_name}")
        };
        return Ok((drive_id, pool_cfg.max_concurrent_streams.max(1)));
    }
    let hub = hf_hub_dir();
    let vol = probe_storage_volume(&hub);
    check_nvme_drive_suitability(&vol, false, DEFAULT_MIN_NVME_READ_MB_S)?;
    let drive_id = if !vol.device.is_empty() {
        vol.device
    } else {
        "default-nvme".to_string()
    };
    Ok((drive_id, 1))
}

/// Opportunistically wrap an `nvme` child process with Linux user cgroups v2
/// (`MemoryHigh` + `MemorySwapMax=0`) and `ionice -c2 -n7` so `mmap` page
/// streaming reclaims clean model pages instead of swapping out desktop apps.
pub fn wrap_nvme_argv(
    argv: Vec<String>,
    cgroup_mem_high_gib: Option<f64>,
    allow_cgroup: bool,
    has_ionice: bool,
    has_systemd_run: bool,
) -> Vec<String> {
    if argv.is_empty() {
        return argv;
    }
    let mut out = Vec::new();
    if allow_cgroup && has_systemd_run {
        if let Some(gib) = cgroup_mem_high_gib.filter(|g| g.is_finite() && *g >= 1.0) {
            let bytes = ((gib * (GIB as f64)).round() as u64).max(GIB);
            out.extend([
                "systemd-run".to_string(),
                "--user".to_string(),
                "--scope".to_string(),
                "--quiet".to_string(),
                "-p".to_string(),
                format!("MemoryHigh={bytes}"),
                "-p".to_string(),
                "MemorySwapMax=0".to_string(),
                "--".to_string(),
            ]);
        }
    }
    if has_ionice {
        out.extend(["ionice".to_string(), "-c2".to_string(), "-n7".to_string()]);
    }
    out.extend(argv);
    out
}

/// Wrap `argv` for live host execution when running an `nvme` process.
pub fn wrap_nvme_argv_live(argv: Vec<String>, state_dir: &Path) -> Vec<String> {
    let reserves = crate::resources::load(state_dir);
    if !reserves.cgroup_sandbox && which("ionice").is_none() {
        return argv;
    }
    let cgroup_mem_high_gib = crate::hardware::live_ram_gib().map(|(total, avail)| {
        let reserve = reserves.ram.gib(total);
        (avail - reserve * 0.5).clamp(2.0, (total - reserve).max(2.0))
    });
    let user_bus_ok = cfg!(target_os = "linux")
        && std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("bus").exists());
    wrap_nvme_argv(
        argv,
        cgroup_mem_high_gib,
        reserves.cgroup_sandbox && user_bus_ok,
        which("ionice").is_some(),
        which("systemd-run").is_some(),
    )
}

/// Pure predicate deciding whether a live swap spike should abort active `nvme` streaming.
pub fn should_abort_on_swap_spike(
    baseline_swap_gib: f64,
    cur_swap_gib: f64,
    max_delta_gib: f64,
    free_ram_gib: f64,
    ram_reserve_gib: f64,
) -> bool {
    if !baseline_swap_gib.is_finite()
        || !cur_swap_gib.is_finite()
        || !max_delta_gib.is_finite()
        || max_delta_gib <= 0.0
    {
        return false;
    }
    let delta = cur_swap_gib - baseline_swap_gib;
    delta > max_delta_gib && free_ram_gib < ram_reserve_gib
}

/// Inspect active `server-*.json` processes in `state_dir`; when none are in `nvme`
/// mode, update `baseline_swap`. When an `nvme` process is active and swap spikes
/// past `resources.max_swap_delta_gib` while free RAM dips below `reserved_ram`,
/// terminate the `nvme` process to drop pagecache and return `(slot, pid, summary)`.
pub fn evict_nvme_slots_on_swap_spike(
    state_dir: &Path,
    baseline_swap: &mut Option<f64>,
    ram_total_gib: Option<f64>,
    ram_avail_gib: Option<f64>,
    swap_used_gib: Option<f64>,
) -> Vec<(String, i64, String)> {
    let (Some(total), Some(avail), Some(cur_swap)) = (ram_total_gib, ram_avail_gib, swap_used_gib)
    else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(state_dir) else {
        return Vec::new();
    };
    let mut active_nvme: Vec<(std::path::PathBuf, String, String, i64)> = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if !name.starts_with("server-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(ent.path()) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let is_nvme = val
            .get("execution_mode")
            .or_else(|| val.get("device"))
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("nvme"));
        let Some(pid) = val.get("pid").and_then(Value::as_i64) else {
            continue;
        };
        if is_nvme && pid_alive(pid) {
            let slot = val
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or("nvme")
                .to_string();
            let model = val
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            active_nvme.push((ent.path(), slot, model, pid));
        }
    }
    if active_nvme.is_empty() {
        *baseline_swap = Some(cur_swap);
        return Vec::new();
    }
    let base = *baseline_swap.get_or_insert(cur_swap);
    let reserves = crate::resources::load(state_dir);
    let ram_reserve = reserves.ram.gib(total);
    if !should_abort_on_swap_spike(
        base,
        cur_swap,
        reserves.max_swap_delta_gib,
        avail,
        ram_reserve,
    ) {
        return Vec::new();
    }
    let mut evicted = Vec::new();
    for (state_file, slot, model, pid) in active_nvme {
        stop_pid(pid);
        let _ = fs::remove_file(&state_file);
        let summary = format!(
            "evicted nvme model '{model}' on slot '{slot}' (swap rose +{:.2} GiB to {:.2} GiB with {:.2} GiB free RAM < {:.2} GiB reserve)",
            cur_swap - base,
            cur_swap,
            avail,
            ram_reserve
        );
        eprintln!("locaility-gateway: thrash guard {summary}");
        evicted.push((slot, pid, summary));
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_rotational_hdd_and_slow_mounts_unless_allowed() {
        let hdd = StorageVolumeInfo {
            path: "/mnt/archive".into(),
            device: "sda".into(),
            tier: StorageTier::RotationalHdd,
            rotational: true,
            free_bytes: 500 * GIB,
            est_read_mb_s: 140.0,
        };
        assert!(check_nvme_drive_suitability(&hdd, false, 400.0).is_err());
        assert!(check_nvme_drive_suitability(&hdd, true, 400.0).is_ok());

        let nvme = StorageVolumeInfo {
            path: "/mnt/fast".into(),
            device: "nvme0n1".into(),
            tier: StorageTier::Nvme,
            rotational: false,
            free_bytes: 1000 * GIB,
            est_read_mb_s: 3500.0,
        };
        assert!(check_nvme_drive_suitability(&nvme, false, 400.0).is_ok());
    }

    #[test]
    fn wraps_nvme_argv_with_cgroup_and_ionice_when_available() {
        let wrapped = wrap_nvme_argv(
            vec!["llama-server".into(), "--port".into(), "18770".into()],
            Some(12.0),
            true,
            true,
            true,
        );
        assert_eq!(wrapped[0], "systemd-run");
        assert!(wrapped.iter().any(|a| a.starts_with("MemoryHigh=")));
        assert!(wrapped.contains(&"MemorySwapMax=0".to_string()));
        assert!(wrapped.contains(&"ionice".to_string()));
        assert_eq!(wrapped.last().map(String::as_str), Some("18770"));
    }

    #[test]
    fn swap_spike_predicate_requires_both_swap_jump_and_low_free_ram() {
        assert!(!should_abort_on_swap_spike(1.0, 2.5, 2.0, 3.0, 8.0));
        assert!(!should_abort_on_swap_spike(1.0, 4.0, 2.0, 12.0, 8.0));
        assert!(should_abort_on_swap_spike(1.0, 3.5, 2.0, 5.0, 8.0));
    }
}
