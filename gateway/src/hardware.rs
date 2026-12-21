// gateway/src/hardware.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware detection, profile selection, and memory/disk budgeting.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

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
            unified: None,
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
            unified: None,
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
            unified: None,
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
            return (
                "llamacpp-single".to_string(),
                vec![
                    format!(
                        "single {} GPU with {} MiB VRAM",
                        gpu.name, gpu.vram_total_mib
                    ),
                    "llama.cpp single GPU layout".to_string(),
                ],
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

fn run_cmd(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn detect_os_name() -> String {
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
    if os_name == "linux" {
        return fs::read_to_string("/proc/meminfo")
            .map(|t| parse_meminfo(&t))
            .unwrap_or((0, 0));
    }
    if os_name == "darwin" {
        let total = run_cmd("sysctl", &["-n", "hw.memsize"])
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        return (total, 0);
    }
    (0, 0)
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
        return parse_macos(&mem, &chip, 0.75).into_iter().collect();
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
            return Ok(info);
        }
    }
    Ok(detect(None))
}

/// The hardware profile for this process, detected once and cached. A
/// detection error yields an empty profile, which callers treat as
/// GPU-capable (issue #27 device defaults only steer slot placement).
pub fn cached_profile() -> String {
    static PROFILE: OnceLock<String> = OnceLock::new();
    PROFILE
        .get_or_init(|| detect_info().map(|info| info.profile).unwrap_or_default())
        .clone()
}

/// GPU list as JSON values for the worker node's /hardware endpoint:
/// nvidia-smi CSV rows become vendor/index/name/vram fields. Empty when
/// nvidia-smi is unavailable or fails.
pub fn detect_gpus_json() -> Vec<Value> {
    if let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut gpus = Vec::new();
            for line in text.lines() {
                let parts: Vec<&str> = line.split(',').map(str::trim).collect();
                if parts.len() >= 4 {
                    if let (Ok(idx), Ok(tot), Ok(free)) = (
                        parts[0].parse::<i64>(),
                        parts[parts.len() - 2].parse::<i64>(),
                        parts[parts.len() - 1].parse::<i64>(),
                    ) {
                        gpus.push(serde_json::json!({
                            "vendor": "nvidia",
                            "index": idx,
                            "name": parts[1..parts.len()-2].join(","),
                            "vram_total_mib": tot,
                            "vram_free_mib": free,
                        }));
                    }
                }
            }
            return gpus;
        }
    }
    Vec::new()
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
        };
        assert_eq!(choose_profile(&base).0, "cpu");

        let mut single = base.clone();
        single.gpus = vec![GpuInfo {
            vendor: "amd".into(),
            index: 0,
            name: "RX 7900 XTX".into(),
            vram_total_mib: 24560,
            vram_free_mib: 24560,
            unified: None,
        }];
        assert_eq!(choose_profile(&single).0, "llamacpp-single");
        assert!(budgets(&single, "llamacpp-single").memory_budget_gib > 20.0);
    }
}
