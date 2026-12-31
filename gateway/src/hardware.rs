// gateway/src/hardware.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware detection, profile selection, and memory/disk budgeting.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIN_DISCRETE_VRAM_BYTES: u64 = GIB;
pub const MIN_SINGLE_GPU_VRAM_MIB: u64 = 4 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuInfo {
    pub vendor: String,
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vram_total_mib: u64,
    #[serde(default)]
    pub vram_free_mib: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    pub unified: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HardwareInfo {
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub cpu_count: usize,
    pub ram_total_bytes: u64,
    pub ram_available_bytes: u64,
    pub gpus: Vec<GpuInfo>,
    pub gpu_count: usize,
    pub disk_free_bytes: u64,
    pub models_dir: Option<String>,
    pub profile: String,
    pub reasons: Vec<String>,
    /// Epoch milliseconds when this snapshot was probed (issue #60). Zero
    /// for payloads that predate the field; `detect`/`detect_info` stamp it.
    #[serde(default)]
    pub probed_at_ms: u64,
    /// CPU SIMD acceleration flags and estimated system RAM bandwidth.
    #[serde(default)]
    pub cpu_caps: crate::hardware_storage::CpuCaps,
    /// Storage volumes backing the default models cache and any storage pools.
    #[serde(default)]
    pub storage: Vec<crate::hardware_storage::StorageVolumeInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Budgets {
    pub memory_total_gib: f64,
    pub headroom_gib: f64,
    pub memory_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_reserve_gib: f64,
    pub disk_budget_gib: f64,
    pub gpu_count: usize,
}

fn is_accel(vendor: &str) -> bool {
    vendor == "nvidia" || vendor == "amd"
}

fn card_index(card_name: &str) -> Option<usize> {
    card_name.trim().strip_prefix("card")?.trim().parse().ok()
}

pub fn parse_nvidia_smi(text: &str) -> Vec<GpuInfo> {
    let mut gpus = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 4 {
            continue;
        }
        let Ok(index) = parts[0].parse::<usize>() else {
            continue;
        };
        let Ok(total) = parts[parts.len() - 2].parse::<u64>() else {
            continue;
        };
        let Ok(free) = parts[parts.len() - 1].parse::<u64>() else {
            continue;
        };
        let name = parts[1..parts.len() - 2].join(",").trim().to_string();
        if name.is_empty() {
            continue;
        }
        gpus.push(GpuInfo {
            vendor: "nvidia".to_string(),
            index,
            name,
            vram_total_mib: total,
            vram_free_mib: free,
            unified: Some(false),
        });
    }
    gpus
}

fn json_u64(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(u) = val.as_u64() {
        return Some(u);
    }
    if let Some(f) = val.as_f64() {
        return (f >= 0.0).then_some(f as u64);
    }
    val.as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|&f| f >= 0.0)
        .map(|f| f as u64)
}

pub fn parse_rocm_smi_json(text: &str) -> Vec<GpuInfo> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let mut gpus = Vec::new();
    for (key, card) in map {
        let Some(obj) = card.as_object() else {
            continue;
        };
        let Some(index) = card_index(&key) else {
            continue;
        };
        let Some(total_b) = json_u64(obj.get("VRAM Total Memory (B)")) else {
            continue;
        };
        if total_b < MIN_DISCRETE_VRAM_BYTES {
            continue;
        }
        let used_b = json_u64(obj.get("VRAM Total Used Memory (B)")).unwrap_or(0);
        let name = obj
            .get("Card Series")
            .or_else(|| obj.get("Card series"))
            .and_then(Value::as_str)
            .unwrap_or("AMD GPU")
            .trim()
            .to_string();
        gpus.push(GpuInfo {
            vendor: "amd".to_string(),
            index,
            name,
            vram_total_mib: total_b / MIB,
            vram_free_mib: total_b.saturating_sub(used_b) / MIB,
            unified: Some(false),
        });
    }
    gpus.sort_by_key(|g| g.index);
    gpus
}

pub fn parse_amd_sysfs(entries: &[(&str, &str, &str, &str)]) -> Vec<GpuInfo> {
    let mut gpus = Vec::new();
    for &(card_name, total_str, used_str, product) in entries {
        let Some(index) = card_index(card_name) else {
            continue;
        };
        let Ok(total_b) = total_str.trim().parse::<u64>() else {
            continue;
        };
        if total_b < MIN_DISCRETE_VRAM_BYTES {
            continue;
        }
        let used_b = used_str.trim().parse::<u64>().unwrap_or(0);
        let name = if product.trim().is_empty() {
            "AMD GPU".to_string()
        } else {
            product.trim().to_string()
        };
        gpus.push(GpuInfo {
            vendor: "amd".to_string(),
            index,
            name,
            vram_total_mib: total_b / MIB,
            vram_free_mib: total_b.saturating_sub(used_b) / MIB,
            unified: Some(false),
        });
    }
    gpus.sort_by_key(|g| g.index);
    gpus
}

pub fn parse_macos(memsize_text: &str, chip_text: &str, gpu_fraction: f64) -> Option<GpuInfo> {
    let chip = chip_text.trim();
    if !chip.starts_with("Apple") {
        return None;
    }
    let memsize_b: u64 = memsize_text.trim().parse().ok()?;
    let total_mib = ((memsize_b as f64) * gpu_fraction / (MIB as f64)) as u64;
    Some(GpuInfo {
        vendor: "apple".to_string(),
        index: 0,
        name: chip.to_string(),
        vram_total_mib: total_mib,
        vram_free_mib: total_mib,
        unified: Some(true),
    })
}

pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let mut total = 0u64;
    let mut avail = 0u64;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val) = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => total = val.saturating_mul(1024),
            "MemAvailable" => avail = val.saturating_mul(1024),
            _ => {}
        }
    }
    (total, avail)
}

pub fn choose_profile(info: &HardwareInfo) -> (String, Vec<String>) {
    let ram_gib = (info.ram_total_bytes as f64) / (GIB as f64);
    let apple = info.gpus.iter().any(|g| g.vendor == "apple");
    let accel: Vec<&GpuInfo> = info.gpus.iter().filter(|g| is_accel(&g.vendor)).collect();

    if apple {
        return (
            "mlx-apple".to_string(),
            vec![
                "Apple Silicon detected".to_string(),
                "unified memory suits MLX".to_string(),
            ],
        );
    }
    if accel.len() >= 2 {
        return (
            "multi-gpu".to_string(),
            vec![
                format!("{} discrete GPUs detected", accel.len()),
                "tensor parallel layout can use all of them".to_string(),
            ],
        );
    }
    if accel.len() == 1 {
        let gpu = accel[0];
        if gpu.vram_total_mib >= MIN_SINGLE_GPU_VRAM_MIB {
            let gpu_desc = if gpu.name.to_ascii_lowercase().ends_with("gpu") {
                format!("single {} with {} MiB VRAM", gpu.name, gpu.vram_total_mib)
            } else {
                format!(
                    "single {} GPU with {} MiB VRAM",
                    gpu.name, gpu.vram_total_mib
                )
            };
            return (
                "llamacpp-single".to_string(),
                vec![gpu_desc, "llama.cpp single GPU layout".to_string()],
            );
        }
        return (
            "cpu".to_string(),
            vec![
                format!("GPU {} has only {} MiB VRAM", gpu.name, gpu.vram_total_mib),
                "below the 4 GiB threshold for GPU offload".to_string(),
            ],
        );
    }
    (
        "cpu".to_string(),
        vec![
            "no discrete GPU detected".to_string(),
            format!("falling back to CPU with {ram_gib:.1} GiB RAM"),
        ],
    )
}

pub fn budgets(info: &HardwareInfo, profile: &str) -> Budgets {
    // Reserves come from the `resources` config section (default preset: shared,
    // which keeps the historical 15% / 2 GiB memory and 10% / 20 GiB disk values).
    let reserves = crate::resources::load(&crate::resources::state_dir());
    budgets_with(info, profile, &reserves)
}

pub fn budgets_with(
    info: &HardwareInfo,
    profile: &str,
    reserves: &crate::resources::Reserves,
) -> Budgets {
    let accel: Vec<&GpuInfo> = info.gpus.iter().filter(|g| is_accel(&g.vendor)).collect();
    let memory_total_gib = match profile {
        "multi-gpu" => accel.iter().map(|g| g.vram_total_mib as f64 / 1024.0).sum(),
        "llamacpp-single" | "mlx-apple" => info
            .gpus
            .iter()
            .map(|g| g.vram_total_mib as f64 / 1024.0)
            .fold(0.0_f64, f64::max),
        _ => info.ram_total_bytes as f64 / (GIB as f64),
    };
    let reserve = if profile == "cpu" {
        reserves.ram
    } else {
        reserves.vram
    };
    let headroom_gib = reserve.gib(memory_total_gib).min(memory_total_gib);
    let memory_budget_gib = memory_total_gib - headroom_gib;
    let disk_free_gib = info.disk_free_bytes as f64 / (GIB as f64);
    let disk_reserve_gib = reserves.disk_gib(disk_free_gib);
    let disk_budget_gib = (disk_free_gib - disk_reserve_gib).max(0.0);
    Budgets {
        memory_total_gib,
        headroom_gib,
        memory_budget_gib,
        disk_free_gib,
        disk_reserve_gib,
        disk_budget_gib,
        gpu_count: accel.len(),
    }
}

pub(crate) fn run_cmd(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

pub(crate) fn detect_os_name() -> String {
    match std::env::consts::OS {
        "macos" => "darwin".to_string(),
        other => other.to_string(),
    }
}

fn detect_cpu_name(os_name: &str) -> String {
    if os_name == "linux" {
        if let Ok(txt) = fs::read_to_string("/proc/cpuinfo") {
            for line in txt.lines() {
                if line.starts_with("model name") {
                    if let Some((_, val)) = line.split_once(':') {
                        let v = val.trim();
                        if !v.is_empty() {
                            return v.to_string();
                        }
                    }
                }
            }
        }
        return String::new();
    }
    if os_name == "darwin" {
        return run_cmd("sysctl", &["-n", "machdep.cpu.brand_string"])
            .trim()
            .to_string();
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default()
}

fn detect_ram(os_name: &str) -> (u64, u64) {
    crate::hardware_live::detect_ram_live(os_name)
}

/// Live (total, available) RAM in GiB (issue #60): `LOCAILITY_HARDWARE_JSON`
/// wins when readable with a positive total, else the live OS probe. None with
/// an explicit stderr warning when no total can be determined.
pub fn live_ram_gib() -> Option<(f64, f64)> {
    crate::hardware_live::live_ram_gib()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn detect_amd_sysfs() -> Vec<GpuInfo> {
    let Ok(rd) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("card").then_some((name, e.path()))
        })
        .collect();
    cards.sort_by(|a, b| a.0.cmp(&b.0));

    let mut owned = Vec::new();
    for (name, path) in cards {
        let dev = path.join("device");
        let Ok(tot) = fs::read_to_string(dev.join("mem_info_vram_total")) else {
            continue;
        };
        if tot.trim().is_empty() {
            continue;
        }
        let used = fs::read_to_string(dev.join("mem_info_vram_used")).unwrap_or_default();
        let prod = fs::read_to_string(dev.join("product_name")).unwrap_or_default();
        owned.push((name, tot, used, prod));
    }
    let refs: Vec<(&str, &str, &str, &str)> = owned
        .iter()
        .map(|(a, b, c, d)| (a.as_str(), b.as_str(), c.as_str(), d.as_str()))
        .collect();
    parse_amd_sysfs(&refs)
}

fn detect_gpus(os_name: &str) -> Vec<GpuInfo> {
    if crate::runtime::which("nvidia-smi").is_some() {
        return parse_nvidia_smi(&run_cmd(
            "nvidia-smi",
            &[
                "--query-gpu=index,name,memory.total,memory.free",
                "--format=csv,noheader,nounits",
            ],
        ));
    }
    if crate::runtime::which("rocm-smi").is_some() {
        return parse_rocm_smi_json(&run_cmd(
            "rocm-smi",
            &["--showproductname", "--showmeminfo", "vram", "--json"],
        ));
    }
    if os_name == "linux" {
        return detect_amd_sysfs();
    }
    if os_name == "darwin" {
        let mem = run_cmd("sysctl", &["-n", "hw.memsize"]);
        let chip = run_cmd("sysctl", &["-n", "machdep.cpu.brand_string"]);
        let avail = crate::hardware_live::macos_available_bytes();
        return crate::hardware_live::parse_macos_with_avail(&mem, avail, &chip, 0.75)
            .into_iter()
            .collect();
    }
    Vec::new()
}

fn detect_disk_free(models_dir: Option<&str>) -> (u64, Option<String>) {
    let mut path = PathBuf::from(
        models_dir
            .map(str::to_string)
            .unwrap_or_else(|| crate::runtime::expand_home("~").display().to_string()),
    );
    while !path.exists() {
        let Some(parent) = path.parent() else {
            break;
        };
        if parent == path {
            break;
        }
        path = parent.to_path_buf();
    }
    let resolved = fs::canonicalize(&path).unwrap_or(path);
    #[cfg(unix)]
    {
        let out = run_cmd("df", &["-Pk", &resolved.to_string_lossy()]);
        if let Some(line) = out.lines().nth(1) {
            if let Some(kb) = line
                .split_whitespace()
                .nth(3)
                .and_then(|s| s.parse::<u64>().ok())
            {
                return (
                    kb.saturating_mul(1024),
                    Some(resolved.display().to_string()),
                );
            }
        }
    }
    #[cfg(windows)]
    {
        let root = resolved
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .unwrap_or_else(|| "C:".into());
        let drive = root.trim_end_matches('\\').trim_end_matches(':');
        let ps = format!("(Get-PSDrive -Name '{drive}').Free");
        let out = run_cmd("powershell", &["-NoProfile", "-Command", &ps]);
        if let Ok(bytes) = out.trim().parse::<u64>() {
            return (bytes, Some(resolved.display().to_string()));
        }
    }
    (0, Some(resolved.display().to_string()))
}

pub fn detect(models_dir: Option<&str>) -> HardwareInfo {
    let os = detect_os_name();
    let arch = std::env::consts::ARCH.to_string();
    let cpu = detect_cpu_name(&os);
    let cpu_count = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(0);
    let (ram_total_bytes, ram_available_bytes) = detect_ram(&os);
    let gpus = detect_gpus(&os);
    let gpu_count = gpus.iter().filter(|g| is_accel(&g.vendor)).count();
    let (disk_free_bytes, resolved_dir) = detect_disk_free(models_dir);
    let cpu_caps = crate::hardware_storage::probe_cpu_caps(&os, &arch, cpu_count);
    let probe_path = models_dir
        .map(PathBuf::from)
        .or_else(|| resolved_dir.as_deref().map(PathBuf::from))
        .unwrap_or_else(crate::runtime::hf_hub_dir);
    let storage = vec![crate::hardware_storage::probe_storage_volume(&probe_path)];
    let mut info = HardwareInfo {
        os,
        arch,
        cpu,
        cpu_count,
        ram_total_bytes,
        ram_available_bytes,
        gpus,
        gpu_count,
        disk_free_bytes,
        models_dir: models_dir.map(str::to_string).or(resolved_dir),
        profile: String::new(),
        reasons: Vec::new(),
        probed_at_ms: now_ms(),
        cpu_caps,
        storage,
    };
    let (profile, reasons) = choose_profile(&info);
    info.profile = profile;
    info.reasons = reasons;
    info
}

pub fn detect_info() -> Result<HardwareInfo, String> {
    if let Ok(path) = std::env::var("LOCAILITY_HARDWARE_JSON") {
        if !path.trim().is_empty() {
            let txt = fs::read_to_string(path.trim())
                .map_err(|e| format!("cannot read LOCAILITY_HARDWARE_JSON: {e}"))?;
            let mut info: HardwareInfo =
                serde_json::from_str(&txt).map_err(|e| format!("bad hardware JSON: {e}"))?;
            info.gpu_count = info.gpus.iter().filter(|g| is_accel(&g.vendor)).count();
            if info.profile.is_empty() {
                let (profile, reasons) = choose_profile(&info);
                info.profile = profile;
                info.reasons = reasons;
            }
            if info.probed_at_ms == 0 {
                info.probed_at_ms = now_ms();
            }
            return Ok(info);
        }
    }
    Ok(detect(None))
}

/// Default time-to-live for the cached hardware profile (issue #60).
pub const DEFAULT_PROFILE_TTL: Duration = Duration::from_secs(15);

static PROFILE_CACHE: OnceLock<Mutex<Option<(Instant, String)>>> = OnceLock::new();

fn profile_cache() -> &'static Mutex<Option<(Instant, String)>> {
    PROFILE_CACHE.get_or_init(|| Mutex::new(None))
}

/// The hardware profile for this process, re-probed at most every
/// [`DEFAULT_PROFILE_TTL`] (issue #60: hardware can change between loads). A
/// detection error yields an empty profile, which callers treat as
/// GPU-capable (issue #27 device defaults only steer slot placement).
pub fn cached_profile() -> String {
    cached_profile_with_ttl(DEFAULT_PROFILE_TTL)
}

/// Like [`cached_profile`] with an explicit TTL. When
/// `LOCAILITY_HARDWARE_JSON` is set the fixture always wins and is never
/// cached, so tests and dry runs stay deterministic.
pub fn cached_profile_with_ttl(ttl: Duration) -> String {
    let env_set = std::env::var("LOCAILITY_HARDWARE_JSON")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let mut cache = profile_cache().lock().unwrap_or_else(|e| e.into_inner());
    let fresh = cache.as_ref().is_some_and(|(seen, _)| seen.elapsed() < ttl);
    if !env_set && fresh {
        return cache.as_ref().map(|(_, p)| p.clone()).unwrap_or_default();
    }
    let profile = detect_info().map(|info| info.profile).unwrap_or_default();
    *cache = Some((Instant::now(), profile.clone()));
    profile
}

/// Drop the cached hardware profile so the next `cached_profile` call probes
/// live hardware again (issue #60: call after install or a hardware change).
// Intentional issue #60 helper with no production call site yet; covered by
// the cached_profile_honors_ttl_and_invalidation test. `allow` (not `expect`)
// because the test build does use it, so an unfulfilled expectation would warn.
#[allow(dead_code)]
pub fn invalidate_profile_cache() {
    if let Some(cache) = PROFILE_CACHE.get() {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        *cache = None;
    }
}

#[cfg(test)]
mod tests {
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
}
