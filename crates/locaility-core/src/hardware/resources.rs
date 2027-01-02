// crates/locaility-core/src/hardware/resources.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! User-configurable resource reserves.
//!
//! The `resources` config section keeps RAM, VRAM, CPU threads and disk free
//! for the rest of the system. Each reserve is a number of GiB (or a thread
//! count), a percentage string such as "15%", or an object
//! {"fraction": 0.15, "min_gib": 2}. A preset sets the defaults:
//! dedicated (minimal reserve), shared (the default, the historical values),
//! and light (leaves more for other work). Explicit keys override the preset.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Issue #60 (milestone 0.7.1 pass 1): a load that can never fit this
/// machine's memory. `need_gib` alone exceeds the live total minus the RAM
/// reserve, so no amount of waiting helps; the scheduler must not queue it
/// and callers surface HTTP 413 with the capacity details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareCapacityError {
    pub need_gib: f64,
    pub live_total_gib: f64,
    pub reserve_gib: f64,
    pub device: String,
    pub message: String,
}

/// Issue #60: a pre-load reserve check failure, split into the two cases the
/// reserve gate handles differently. `HardwareCapacity` means the load can
/// never fit (fail fast, never queue); `TransientContention` means free
/// memory is currently below the reserve but may come back (queue behind the
/// FIFO gate until it fits or the deadline passes).
#[derive(Debug, Clone, PartialEq)]
pub enum LoadCheckError {
    HardwareCapacity(HardwareCapacityError),
    TransientContention(String),
}

impl std::fmt::Display for LoadCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HardwareCapacity(cap) => f.write_str(&cap.message),
            Self::TransientContention(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LoadCheckError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reserve {
    /// Fraction of the total (0.15 = 15%).
    pub fraction: f64,
    /// Minimum reserve in GiB.
    pub min_gib: f64,
}

impl Reserve {
    pub fn gib(self, total_gib: f64) -> f64 {
        (total_gib * self.fraction).max(self.min_gib)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reserves {
    pub preset: String,
    pub ram: Reserve,
    pub vram: Reserve,
    pub disk_fraction: f64,
    pub disk_min_gib: f64,
    pub cpu_threads: usize,
    pub cgroup_sandbox: bool,
    pub max_swap_delta_gib: f64,
}

/// Split resource requirements for 4-tier loads (`gpu`, `hybrid`, `cpu`, `nvme`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResourceNeed {
    pub vram_gib: Option<f64>,
    pub ram_gib: Option<f64>,
    pub drive_id: Option<String>,
    pub max_drive_streams: usize,
    pub device: String,
}

impl Reserves {
    pub fn disk_gib(&self, disk_free_gib: f64) -> f64 {
        (disk_free_gib * self.disk_fraction).max(self.disk_min_gib)
    }
}

pub fn preset(name: &str) -> Option<Reserves> {
    let make = |preset: &str, frac: f64, min: f64, dfrac: f64, dmin: f64, cpu: usize| Reserves {
        preset: preset.to_string(),
        ram: Reserve {
            fraction: frac,
            min_gib: min,
        },
        vram: Reserve {
            fraction: frac,
            min_gib: min,
        },
        disk_fraction: dfrac,
        disk_min_gib: dmin,
        cpu_threads: cpu,
        cgroup_sandbox: true,
        max_swap_delta_gib: 2.0,
    };
    match name {
        "dedicated" => Some(make("dedicated", 0.05, 0.5, 0.02, 5.0, 0)),
        "shared" => Some(make("shared", 0.15, 2.0, 0.10, 20.0, 0)),
        "light" => Some(make("light", 0.30, 4.0, 0.20, 40.0, 2)),
        _ => None,
    }
}

fn parse_reserve(
    v: &Value,
    base: Reserve,
    total_hint_disk: bool,
) -> Option<(Reserve, Option<f64>)> {
    let _ = total_hint_disk;
    match v {
        Value::Number(n) => n.as_f64().filter(|x| *x >= 0.0).map(|g| {
            (
                Reserve {
                    fraction: 0.0,
                    min_gib: g,
                },
                None,
            )
        }),
        Value::String(s) => {
            let t = s.trim();
            if let Some(p) = t.strip_suffix('%') {
                p.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|x| (0.0..=100.0).contains(x))
                    .map(|p| {
                        (
                            Reserve {
                                fraction: p / 100.0,
                                min_gib: 0.0,
                            },
                            None,
                        )
                    })
            } else {
                let lower = t.to_ascii_lowercase();
                let num = ["gib", "gb", "g"]
                    .iter()
                    .find_map(|suf| lower.strip_suffix(suf))
                    .unwrap_or(lower.as_str())
                    .trim();
                num.parse::<f64>().ok().filter(|x| *x >= 0.0).map(|g| {
                    (
                        Reserve {
                            fraction: 0.0,
                            min_gib: g,
                        },
                        None,
                    )
                })
            }
        }
        Value::Object(o) => {
            let mut r = base;
            if let Some(f) = o.get("fraction").and_then(Value::as_f64) {
                r.fraction = f.clamp(0.0, 1.0);
            }
            if let Some(m) = o.get("min_gib").and_then(Value::as_f64) {
                r.min_gib = m.max(0.0);
            }
            Some((r, None))
        }
        _ => None,
    }
}

/// Resolve reserves from the whole config (reads `resources`).
pub fn from_config(cfg: &Value) -> Reserves {
    let res = cfg.get("resources");
    let name = res
        .and_then(|r| r.get("preset"))
        .and_then(Value::as_str)
        .unwrap_or("shared");
    let mut out = preset(name).unwrap_or_else(|| preset("shared").unwrap());
    let Some(res) = res else { return out };
    if let Some(v) = res.get("reserved_ram") {
        if let Some((r, _)) = parse_reserve(v, out.ram, false) {
            out.ram = r;
        }
    }
    if let Some(v) = res.get("reserved_vram") {
        if let Some((r, _)) = parse_reserve(v, out.vram, false) {
            out.vram = r;
        }
    }
    if let Some(v) = res.get("reserved_disk") {
        if let Some((r, _)) = parse_reserve(
            v,
            Reserve {
                fraction: out.disk_fraction,
                min_gib: out.disk_min_gib,
            },
            true,
        ) {
            out.disk_fraction = r.fraction;
            out.disk_min_gib = r.min_gib;
        }
    }
    if let Some(c) = res.get("reserved_cpu_threads").and_then(Value::as_u64) {
        out.cpu_threads = c as usize;
    }
    if let Some(b) = res.get("cgroup_sandbox").and_then(Value::as_bool) {
        out.cgroup_sandbox = b;
    }
    if let Some(d) = res
        .get("max_swap_delta_gib")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        out.max_swap_delta_gib = d;
    }
    out
}

/// Threads llama-server may use once `reserved` threads are kept free.
/// None when nothing is reserved or the count is unknown.
pub fn thread_limit(cpus: usize, reserved: usize) -> Option<usize> {
    if reserved == 0 || cpus == 0 {
        return None;
    }
    Some(cpus.saturating_sub(reserved).max(1))
}

/// True when the user already set llama-server threads in `server_args`.
pub fn threads_set(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(a.as_str(), "-t" | "--threads" | "-tb" | "--threads-batch")
            || a.starts_with("--threads=")
            || a.starts_with("--threads-batch=")
    })
}

/// Load reserves from `<state_dir>/config.json`; defaults when missing.
pub fn load(state_dir: &std::path::Path) -> Reserves {
    from_config(&state_config(state_dir))
}

fn state_config(state_dir: &std::path::Path) -> Value {
    std::fs::read_to_string(state_dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null)
}

/// `resources.load_queue_timeout_s` from `<state_dir>/config.json`; None when
/// the key is unset or unreadable. The reserve gate uses it to bound how long
/// a load waits for the resource reserve; the gateway `queue_timeout_s` is
/// the default when this is None (see crate::reserve_gate).
pub fn load_queue_timeout_s(state_dir: &std::path::Path) -> Option<f64> {
    state_config(state_dir)
        .get("resources")?
        .get("load_queue_timeout_s")?
        .as_f64()
}

/// State directory: LOCAILITY_STATE, else ~/.local/state/locaility.
pub fn state_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("LOCAILITY_STATE").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir).join("locaility");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    std::path::PathBuf::from(home).join(".local/state/locaility")
}

/// Pure classification of one resource check (issue #60). `extra` is the RAM
/// (or VRAM) the app guard says other processes hold. Permanent when `need`
/// exceeds the live total minus the reserve even with zero contention;
/// transient when the current free amount minus (need + extra) dips below the
/// reserve. A 1e-9 epsilon keeps float noise from flipping either verdict.
// The five measurements and four format strings are all load-bearing inputs to
// this pure classifier; a wrapper struct would only add indirection at every
// call site without grouping related state.
#[allow(clippy::too_many_arguments)]
fn classify_memory_check(
    need: f64,
    extra: f64,
    live_total: f64,
    live_free: f64,
    reserve: f64,
    preset: &str,
    mem_label: &str,
    app_suffix: &str,
    device: &str,
) -> Result<(), LoadCheckError> {
    const EPS: f64 = 1e-9;
    let held = if extra > 0.0 {
        format!(" (+{extra:.1} GiB held by apps)")
    } else {
        String::new()
    };
    let message = || {
        format!(
            "resource reserve: loading needs about {need:.1} GiB {mem_label}{held}, \
             {live_free:.1} GiB free, reserve {reserve:.1} GiB (resources preset {preset}){app_suffix}"
        )
    };
    let limit = (live_total - reserve).max(0.0);
    if need > limit + EPS {
        return Err(LoadCheckError::HardwareCapacity(HardwareCapacityError {
            need_gib: need,
            live_total_gib: live_total,
            reserve_gib: reserve,
            device: device.to_string(),
            message: message(),
        }));
    }
    if live_free - (need + extra) + EPS < reserve {
        return Err(LoadCheckError::TransientContention(message()));
    }
    Ok(())
}

/// Issue #60: the pre-load capacity check the reserve gate runs BEFORE
/// queueing. Only permanent failures (the load can never fit) produce Err;
/// transient contention returns Ok here and the gate re-checks in its FIFO
/// loop. Respects LOCAILITY_SKIP_RESERVE_CHECK.
pub fn check_physical_capacity(
    state_dir: &std::path::Path,
    need_gib: Option<f64>,
    device: &str,
) -> Result<(), HardwareCapacityError> {
    match check_load_classified(state_dir, need_gib, device) {
        Ok(()) => Ok(()),
        Err(LoadCheckError::HardwareCapacity(cap)) => Err(cap),
        Err(LoadCheckError::TransientContention(_)) => Ok(()),
    }
}

/// Issue #60 pass 1: the pre-load reserve check with classified errors. Live
/// OS RAM probing replaces the /proc/meminfo read (the
/// LOCAILITY_HARDWARE_JSON fixture still wins for tests); a "cpu" load runs
/// only the RAM check, any other device keeps the RAM + VRAM check and now
/// also counts Apple unified memory. When no RAM total can be determined the
/// RAM check is skipped (hardware_live already warned on stderr).
pub fn check_load_classified(
    state_dir: &std::path::Path,
    need_gib: Option<f64>,
    device: &str,
) -> Result<(), LoadCheckError> {
    let split = if device.eq_ignore_ascii_case("cpu") || device.eq_ignore_ascii_case("nvme") {
        ResourceNeed {
            vram_gib: None,
            ram_gib: need_gib,
            drive_id: None,
            max_drive_streams: 1,
            device: device.to_string(),
        }
    } else {
        ResourceNeed {
            vram_gib: need_gib,
            ram_gib: need_gib,
            drive_id: None,
            max_drive_streams: 1,
            device: device.to_string(),
        }
    };
    check_split_load_classified(state_dir, &split)
}

/// 4-tier split pre-load capacity check (permanent failure only).
pub fn check_split_physical_capacity(
    state_dir: &std::path::Path,
    need: &ResourceNeed,
) -> Result<(), HardwareCapacityError> {
    match check_split_load_classified(state_dir, need) {
        Ok(()) => Ok(()),
        Err(LoadCheckError::HardwareCapacity(cap)) => Err(cap),
        Err(LoadCheckError::TransientContention(_)) => Ok(()),
    }
}

/// 4-tier split pre-load reserve check supporting independent VRAM and RAM needs.
pub fn check_split_load_classified(
    state_dir: &std::path::Path,
    split: &ResourceNeed,
) -> Result<(), LoadCheckError> {
    if std::env::var_os("LOCAILITY_SKIP_RESERVE_CHECK").is_some() {
        return Ok(());
    }
    let r = load(state_dir);
    let assessment = crate::app_guard::assess_from_state(state_dir);
    let extra_ram = assessment.extra_ram_gib;
    let extra_vram = assessment.extra_vram_gib;
    let app_suffix = assessment
        .reason
        .as_deref()
        .map(|reason| format!("; app guard: {reason}"))
        .unwrap_or_default();
    let device = split.device.as_str();
    let skip_gpu = device.eq_ignore_ascii_case("cpu")
        || (device.eq_ignore_ascii_case("nvme") && split.vram_gib.is_none());
    let hw_info = (!skip_gpu)
        .then(|| crate::hardware::cached_detect_info().ok())
        .flatten();
    let discrete_gpu_vram = hw_info.as_ref().is_some_and(|info| {
        if info.profile == "cpu" {
            return false;
        }
        let accel: Vec<_> = info
            .gpus
            .iter()
            .filter(|g| is_vram_vendor(&g.vendor) || g.unified == Some(true))
            .collect();
        let total_vram: f64 = accel.iter().map(|g| g.vram_total_mib as f64 / 1024.0).sum();
        let unified = accel.iter().any(|g| g.unified == Some(true));
        total_vram > 0.0 && !unified
    });
    let raw_ram = split.ram_gib.unwrap_or(0.0);
    let ram_need = if device.eq_ignore_ascii_case("gpu")
        && discrete_gpu_vram
        && split.ram_gib == split.vram_gib
        && raw_ram > 0.0
    {
        // Weights upload into discrete GDDR VRAM (`mmap` page cache is reclaimable);
        // reserve bounded host RAM for backend process + Vulkan/CUDA staging overhead.
        (raw_ram * 0.15).clamp(0.5, 1.5).min(raw_ram)
    } else {
        raw_ram
    };
    if let Some((total, free)) = crate::hardware::live_ram_gib() {
        let reserve = r.ram.gib(total);
        classify_memory_check(
            ram_need,
            extra_ram,
            total,
            free,
            reserve,
            &r.preset,
            "RAM",
            &app_suffix,
            device,
        )?;
    }
    if skip_gpu {
        return Ok(());
    }
    let vram_need = split.vram_gib.unwrap_or(0.0);
    if let Some(info) = hw_info {
        if info.profile != "cpu" {
            let accel: Vec<_> = info
                .gpus
                .iter()
                .filter(|g| is_vram_vendor(&g.vendor) || g.unified == Some(true))
                .collect();
            let total: f64 = accel.iter().map(|g| g.vram_total_mib as f64 / 1024.0).sum();
            if total > 0.0 {
                let free: f64 = accel.iter().map(|g| g.vram_free_mib as f64 / 1024.0).sum();
                let unified = accel.iter().any(|g| g.unified == Some(true));
                let mem_label = if unified { "unified memory" } else { "VRAM" };
                let reserve = r.vram.gib(total);
                classify_memory_check(
                    vram_need,
                    extra_vram,
                    total,
                    free,
                    reserve,
                    &r.preset,
                    mem_label,
                    &app_suffix,
                    device,
                )?;
            } else {
                eprintln!(
                    "locaility-gateway: warning: profile '{}' reports no GPU memory totals; pre-load VRAM check skipped",
                    info.profile
                );
            }
        }
    }
    Ok(())
}

/// Vendors whose memory counts toward the VRAM reserve (issue #60 adds Apple
/// unified memory; `unified: true` GPUs count regardless of vendor).
fn is_vram_vendor(vendor: &str) -> bool {
    matches!(vendor, "nvidia" | "amd" | "apple")
}

/// Live check before a model load. Returns Err(reason) when loading a model of
/// `need_gib` would leave less free RAM than the RAM reserve, or less free VRAM
/// than the VRAM reserve on GPU profiles. Unknown values skip that check.
///
/// App-aware (issue #22): when heavy creative or game-dev apps are running
/// (app_guard), the memory they hold counts as part of the load's cost, and
/// the failure reason names them. Issue #60: the check now probes live RAM on
/// every call instead of only reading /proc/meminfo.
#[cfg_attr(not(test), allow(dead_code))]
pub fn check_load(state_dir: &std::path::Path, need_gib: Option<f64>) -> Result<(), String> {
    check_load_for_device(state_dir, need_gib, "gpu").map_err(|e| e.to_string())
}

/// Like [`check_load`] but device-aware (issue #27): a "cpu" load runs only
/// the RAM reserve check (CPU slots never wait on VRAM headroom); any other
/// device keeps the full RAM + VRAM check. Issue #60: a thin wrapper over
/// [`check_load_classified`] that flattens the classified error to its
/// message for callers that only need the reason text.
pub fn check_load_for_device(
    state_dir: &std::path::Path,
    need_gib: Option<f64>,
    device: &str,
) -> Result<(), String> {
    check_load_classified(state_dir, need_gib, device).map_err(|e| e.to_string())
}

/// The /admin/resources payload: preset, the resolved reserves in GiB, and
/// the app-guard assessment (detected apps, extra RAM/VRAM, slot cap, reason).
/// Cheap and deterministic enough for the dashboard's 1 s snapshot compare.
pub fn snapshot(state_dir: &std::path::Path) -> Value {
    let r = load(state_dir);
    let assessment = crate::app_guard::assess_from_state(state_dir);
    // Issue #60: live RAM probe (fixture wins in tests) instead of a
    // /proc/meminfo read, so the reserve shown matches the pre-load check.
    let ram_total = crate::hardware::live_ram_gib().map(|(total, _)| total);
    let ram_reserve_gib = ram_total.map(|t| (r.ram.gib(t) * 100.0).round() / 100.0);
    let mut vram_reserve_gib = None;
    if let Ok(info) = crate::hardware::cached_detect_info() {
        if info.profile != "cpu" {
            let total: f64 = info
                .gpus
                .iter()
                .filter(|g| is_vram_vendor(&g.vendor) || g.unified == Some(true))
                .map(|g| g.vram_total_mib as f64 / 1024.0)
                .sum();
            if total > 0.0 {
                vram_reserve_gib = Some((r.vram.gib(total) * 100.0).round() / 100.0);
            }
        }
    }
    serde_json::json!({
        "preset": r.preset,
        "ram_reserve_gib": ram_reserve_gib,
        "vram_reserve_gib": vram_reserve_gib,
        "app_assessment": {
            "app_aware": assessment.app_aware,
            "reason": assessment.reason,
            "detected": assessment.detected,
            "extra_ram_gib": assessment.extra_ram_gib,
            "extra_vram_gib": assessment.extra_vram_gib,
            "max_slots_cap": assessment.max_slots_cap,
            "defer_heavy_jobs": assessment.defer_heavy_jobs,
        },
    })
}

#[cfg(test)]
#[path = "resources_tests.rs"]
mod load_tests;
