// crates/locaility-core/src/hardware/hardware_storage.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CPU SIMD capability detection and multi-drive storage tier/bandwidth probing.
//!
//! Every probe is best-effort and non-destructive: missing sysfs nodes or
//! virtual block mappings degrade cleanly to conservative defaults.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuCaps {
    pub avx2: bool,
    pub avx512f: bool,
    pub avx512_vnni: bool,
    pub avx512_bf16: bool,
    pub amx_tile: bool,
    pub amx_int8: bool,
    pub neon: bool,
    pub dotprod: bool,
    pub i8mm: bool,
    pub physical_cores: usize,
    pub numa_nodes: usize,
    pub est_ram_bw_gb_s: f64,
}

impl CpuCaps {
    /// Relative compute efficiency factor (`0.55..=1.25`) on quantized CPU kernels.
    pub fn simd_efficiency(&self) -> f64 {
        if self.amx_int8 || self.amx_tile {
            1.20
        } else if self.avx512_vnni || self.avx512_bf16 || self.i8mm {
            1.05
        } else if self.avx512f || (self.neon && self.dotprod) {
            0.92
        } else if self.avx2 || self.neon {
            0.80
        } else {
            0.55
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageTier {
    Nvme,
    SataSsd,
    RotationalHdd,
    NetworkFs,
    #[default]
    Unknown,
}

impl StorageTier {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nvme" | "pcie" => Some(Self::Nvme),
            "sata_ssd" | "sata" | "ssd" => Some(Self::SataSsd),
            "rotational_hdd" | "hdd" | "rotational" => Some(Self::RotationalHdd),
            "network_fs" | "nfs" | "smb" | "cifs" => Some(Self::NetworkFs),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvme => "nvme",
            Self::SataSsd => "sata_ssd",
            Self::RotationalHdd => "rotational_hdd",
            Self::NetworkFs => "network_fs",
            Self::Unknown => "unknown",
        }
    }

    /// Compatible benchmark-schema token (`nvme`, `sata_ssd`, `hdd`, `unknown`).
    pub fn bench_token(self) -> &'static str {
        match self {
            Self::Nvme => "nvme",
            Self::SataSsd => "sata_ssd",
            Self::RotationalHdd => "hdd",
            Self::NetworkFs | Self::Unknown => "unknown",
        }
    }

    pub fn is_rotational(self) -> bool {
        matches!(self, Self::RotationalHdd)
    }

    pub fn default_read_mb_s(self) -> f64 {
        match self {
            Self::Nvme => 3500.0,
            Self::SataSsd => 520.0,
            Self::RotationalHdd => 140.0,
            Self::NetworkFs => 250.0,
            Self::Unknown => 350.0,
        }
    }
}

impl std::fmt::Display for StorageTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageVolumeInfo {
    pub path: String,
    pub device: String,
    pub tier: StorageTier,
    pub rotational: bool,
    pub free_bytes: u64,
    pub est_read_mb_s: f64,
}

fn has_flag(list: &[String], names: &[&str]) -> bool {
    names.iter().any(|n| list.iter().any(|f| f == n))
}

fn is_arm(arch: &str) -> bool {
    let a = arch.to_ascii_lowercase();
    a.starts_with("arm") || a.starts_with("aarch")
}

fn is_network_fs(fs: &str) -> bool {
    matches!(
        fs,
        "nfs"
            | "nfs4"
            | "nfsd"
            | "cifs"
            | "smb2"
            | "smb3"
            | "smbfs"
            | "9p"
            | "9pfuse"
            | "sshfs"
            | "fuse.sshfs"
            | "afs"
            | "lustre"
            | "gpfs"
            | "glusterfs"
            | "fuse.glusterfs"
            | "ceph"
    )
}

pub fn parse_linux_cpuinfo_caps(text: &str, arch: &str, logical_cpus: usize) -> CpuCaps {
    let mut caps = CpuCaps::default();
    let mut flags: Vec<String> = Vec::new();
    let mut features: Vec<String> = Vec::new();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut sockets: Vec<String> = Vec::new();
    let mut phys = String::new();
    let mut cores_hint = 0usize;

    for raw in text.lines() {
        let Some((key, val)) = raw.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "flags" => flags.extend(val.split_whitespace().map(|s| s.to_ascii_lowercase())),
            "Features" => features.extend(val.split_whitespace().map(|s| s.to_ascii_lowercase())),
            "physical id" => {
                phys = val.to_string();
                if !sockets.contains(&phys) {
                    sockets.push(phys.clone());
                }
            }
            "core id" => pairs.push((phys.clone(), val.to_string())),
            "cpu cores" => {
                if let Ok(n) = val.parse::<usize>() {
                    cores_hint = cores_hint.max(n);
                }
            }
            _ => {}
        }
    }

    let mut physical = if !pairs.is_empty() {
        pairs.sort();
        pairs.dedup();
        pairs.len()
    } else {
        0
    };
    if physical == 0 {
        let sock = sockets.len().max(1);
        physical = cores_hint.saturating_mul(sock);
    }
    if physical == 0 {
        physical = logical_cpus.max(1);
    }

    caps.avx2 = has_flag(&flags, &["avx2"]);
    caps.avx512f = has_flag(&flags, &["avx512f"]);
    caps.avx512_vnni = has_flag(&flags, &["avx512_vnni", "avx512vnni"]);
    caps.avx512_bf16 = has_flag(&flags, &["avx512_bf16", "avx512bf16"]);
    caps.amx_tile = has_flag(&flags, &["amx_tile", "amxtile"]);
    caps.amx_int8 = has_flag(&flags, &["amx_int8", "amxint8"]);
    caps.neon = is_arm(arch) || has_flag(&flags, &["neon"]) || has_flag(&features, &["asimd"]);
    caps.dotprod = has_flag(&features, &["asimddp"]) || has_flag(&flags, &["dotprod"]);
    caps.i8mm = has_flag(&features, &["i8mm"]);
    caps.physical_cores = physical;
    caps.numa_nodes = sockets.len().max(1);
    caps.est_ram_bw_gb_s = if caps.amx_int8 || caps.amx_tile || sockets.len() >= 2 {
        110.0
    } else if caps.avx512f {
        64.0
    } else if caps.avx2 || caps.i8mm {
        44.0
    } else {
        28.0
    };
    caps
}

/// Strip Linux partition suffixes (`nvme0n1p2` -> `nvme0n1`, `sda1` -> `sda`).
pub fn base_block_disk_name(dev_name: &str) -> String {
    let base = dev_name
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(dev_name.trim())
        .to_ascii_lowercase();
    if base.starts_with("nvme") || base.starts_with("mmcblk") || base.starts_with("loop") {
        if let Some(p_idx) = base.rfind('p') {
            let head = &base[..p_idx];
            let tail = &base[p_idx + 1..];
            if !tail.is_empty()
                && tail.bytes().all(|b| b.is_ascii_digit())
                && head.as_bytes().last().is_some_and(u8::is_ascii_digit)
            {
                return head.to_string();
            }
        }
        return base;
    }
    if base.starts_with("sd")
        || base.starts_with("hd")
        || base.starts_with("vd")
        || base.starts_with("xvd")
    {
        return base
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .to_string();
    }
    base
}

pub fn classify_block_device(
    dev_name: &str,
    rotational_flag: Option<&str>,
    fstype: Option<&str>,
) -> StorageTier {
    if let Some(fs) = fstype {
        if is_network_fs(fs.trim().to_ascii_lowercase().as_str()) {
            return StorageTier::NetworkFs;
        }
    }
    let disk = base_block_disk_name(dev_name);
    if disk.starts_with("nvme") || disk.starts_with("nvmf") {
        return StorageTier::Nvme;
    }
    if disk.starts_with("mmcblk") {
        return StorageTier::SataSsd;
    }
    if disk.is_empty()
        || disk.starts_with("loop")
        || disk.starts_with("zram")
        || disk.starts_with("ram")
    {
        return StorageTier::Unknown;
    }
    match rotational_flag.map(str::trim) {
        Some("1") => StorageTier::RotationalHdd,
        Some("0") => StorageTier::SataSsd,
        _ => StorageTier::Unknown,
    }
}

fn count_linux_numa_nodes() -> Option<usize> {
    let rd = fs::read_dir("/sys/devices/system/node").ok()?;
    let n = rd
        .flatten()
        .filter(|e| {
            let s = e.file_name().to_string_lossy().to_string();
            s.strip_prefix("node")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    (n > 0).then_some(n)
}

pub fn probe_cpu_caps(os_name: &str, arch: &str, logical_cpus: usize) -> CpuCaps {
    let os = os_name.to_ascii_lowercase();
    if os.contains("linux") || os.contains("android") {
        if let Ok(text) = fs::read_to_string("/proc/cpuinfo") {
            let mut caps = parse_linux_cpuinfo_caps(&text, arch, logical_cpus);
            if let Some(numa) = count_linux_numa_nodes() {
                caps.numa_nodes = numa;
                if numa >= 2 && caps.est_ram_bw_gb_s < 90.0 {
                    caps.est_ram_bw_gb_s = 96.0;
                }
            }
            return caps;
        }
    }
    if os == "darwin" {
        let arm = is_arm(arch);
        return CpuCaps {
            neon: arm,
            dotprod: arm,
            i8mm: arm,
            physical_cores: logical_cpus.max(1),
            numa_nodes: 1,
            est_ram_bw_gb_s: if arm { 150.0 } else { 40.0 },
            ..CpuCaps::default()
        };
    }
    CpuCaps {
        neon: is_arm(arch),
        avx2: !is_arm(arch),
        physical_cores: logical_cpus.max(1),
        numa_nodes: 1,
        est_ram_bw_gb_s: 36.0,
        ..CpuCaps::default()
    }
}

fn resolve_existing_ancestor(path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    while !cur.exists() {
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
    }
    fs::canonicalize(&cur).unwrap_or(cur)
}

fn mount_device_and_fstype(path: &Path) -> (String, Option<String>) {
    let Ok(mounts) = fs::read_to_string("/proc/self/mountinfo") else {
        return (String::new(), None);
    };
    let target = path.to_string_lossy().to_string();
    let mut best: Option<(usize, String, String)> = None;
    for line in mounts.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_id), Some(_parent), Some(_maj_min), Some(_root), Some(mp)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let matches_mp = mp == "/"
            || target == mp
            || (target.starts_with(mp) && target.as_bytes().get(mp.len()) == Some(&b'/'));
        if !matches_mp {
            continue;
        }
        let len = mp.len();
        if best.as_ref().is_some_and(|(prev, _, _)| *prev > len) {
            continue;
        }
        if let Some(idx) = line.find(" - ") {
            let mut tail = line[idx + 3..].split_whitespace();
            let fstype = tail.next().unwrap_or_default().to_string();
            let src = tail.next().unwrap_or_default().to_string();
            best = Some((len, src, fstype));
        }
    }
    match best {
        Some((_, src, fstype)) => (src, (!fstype.is_empty()).then_some(fstype)),
        None => (String::new(), None),
    }
}

/// Resolve dm-crypt / LVM / RAID virtual block slaves back to an underlying physical disk.
fn resolve_linux_underlying_disk(device: &str) -> String {
    let raw_base = device.trim().rsplit('/').next().unwrap_or("").to_string();
    if raw_base.is_empty() {
        return String::new();
    }
    let resolved_name = if device.starts_with("/dev/mapper/") {
        fs::canonicalize(device)
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or(raw_base)
    } else {
        raw_base
    };
    let mut cur = base_block_disk_name(&resolved_name);
    for _ in 0..3 {
        let slaves_dir = format!("/sys/class/block/{cur}/slaves");
        let Ok(mut rd) = fs::read_dir(&slaves_dir) else {
            break;
        };
        let Some(Ok(first)) = rd.next() else {
            break;
        };
        let slave = first.file_name().to_string_lossy().to_string();
        cur = base_block_disk_name(&slave);
    }
    cur
}

fn rotational_flag_for_disk(disk: &str) -> Option<String> {
    if disk.is_empty() {
        return None;
    }
    fs::read_to_string(format!("/sys/block/{disk}/queue/rotational"))
        .ok()
        .map(|s| s.trim().to_string())
}

fn free_bytes_via_df(path: &Path) -> u64 {
    let Ok(out) = std::process::Command::new("df")
        .arg("-Pk")
        .arg(path)
        .output()
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            if let Ok(avail_kb) = cols[3].parse::<u64>() {
                return avail_kb.saturating_mul(1024);
            }
        }
    }
    0
}

pub fn probe_storage_volume(path: &Path) -> StorageVolumeInfo {
    let resolved = resolve_existing_ancestor(path);
    let (mount_dev, fstype) = mount_device_and_fstype(&resolved);
    let phys_disk = resolve_linux_underlying_disk(&mount_dev);
    let dev_for_class = if !phys_disk.is_empty() {
        phys_disk.as_str()
    } else {
        mount_dev.as_str()
    };
    let rot = rotational_flag_for_disk(&phys_disk);
    let mut tier = classify_block_device(dev_for_class, rot.as_deref(), fstype.as_deref());
    if tier == StorageTier::Unknown && cfg!(target_os = "macos") {
        tier = StorageTier::Nvme;
    }
    let free_bytes = free_bytes_via_df(&resolved);
    StorageVolumeInfo {
        path: path.display().to_string(),
        device: if !phys_disk.is_empty() {
            phys_disk
        } else {
            mount_dev
        },
        tier,
        rotational: tier.is_rotational(),
        free_bytes,
        est_read_mb_s: tier.default_read_mb_s(),
    }
}

/// Process-lifetime cached `(CpuCaps, Vec<StorageVolumeInfo>)` for high-frequency
/// `/admin/nodes` and `/dashboard/ws` snapshots (zero subprocess churn on hot paths).
pub fn cached_local_caps_and_storage() -> &'static (CpuCaps, Vec<StorageVolumeInfo>) {
    static CACHE: std::sync::OnceLock<(CpuCaps, Vec<StorageVolumeInfo>)> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let logical = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let caps = probe_cpu_caps(std::env::consts::OS, std::env::consts::ARCH, logical);
        let hub = crate::fs_paths::hf_hub_dir();
        let vol = probe_storage_volume(&hub);
        (caps, vec![vol])
    })
}

/// Optional bounded read-only micro-probe on an existing weight file (`<= max_bytes`)
/// to refine sequential read bandwidth estimates without writing to disk.
pub fn measure_file_read_mb_s(file_path: &Path, max_bytes: usize) -> Option<f64> {
    let cap = max_bytes.clamp(1024 * 1024, 64 * 1024 * 1024);
    let mut f = File::open(file_path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() < (4 * 1024 * 1024) {
        return None;
    }
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0usize;
    let started = Instant::now();
    while total < cap {
        let want = (cap - total).min(buf.len());
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 {
            break;
        }
        total += n;
    }
    let secs = started.elapsed().as_secs_f64();
    if total == 0 || secs <= 1e-6 {
        return None;
    }
    Some(((total as f64) / (1024.0 * 1024.0)) / secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_x86_flags_and_simd_efficiency() {
        let text = "processor\t: 0\nphysical id\t: 0\ncore id\t: 0\ncpu cores\t: 2\nflags\t\t: fpu avx2 avx512f avx512_vnni amx_tile\nprocessor\t: 1\nphysical id\t: 0\ncore id\t: 1\ncpu cores\t: 2\nflags\t\t: fpu avx2 avx512f avx512_vnni amx_tile\n";
        let caps = parse_linux_cpuinfo_caps(text, "x86_64", 4);
        assert!(caps.avx2 && caps.avx512f && caps.avx512_vnni && caps.amx_tile);
        assert!(!caps.neon);
        assert_eq!(caps.physical_cores, 2);
        assert!(caps.simd_efficiency() > 1.1);
    }

    #[test]
    fn parses_arm_features() {
        let text = "processor\t: 0\nFeatures\t: fp asimd evtstrm asimddp i8mm\n";
        let caps = parse_linux_cpuinfo_caps(text, "aarch64", 8);
        assert!(caps.neon && caps.dotprod && caps.i8mm);
        assert_eq!(caps.physical_cores, 8);
    }

    #[test]
    fn strips_nvme_and_sata_partition_suffixes_accurately() {
        assert_eq!(base_block_disk_name("/dev/nvme0n1p2"), "nvme0n1");
        assert_eq!(base_block_disk_name("/dev/nvme0n1"), "nvme0n1");
        assert_eq!(base_block_disk_name("/dev/mmcblk0p1"), "mmcblk0");
        assert_eq!(base_block_disk_name("/dev/sda3"), "sda");
    }

    #[test]
    fn classifies_nvme_sata_hdd_and_network_mounts() {
        assert_eq!(
            classify_block_device("/dev/nvme0n1p2", Some("0"), Some("ext4")),
            StorageTier::Nvme
        );
        assert_eq!(
            classify_block_device("/dev/sda1", Some("1"), Some("ext4")),
            StorageTier::RotationalHdd
        );
        assert_eq!(
            classify_block_device("/dev/sda1", Some("0"), Some("xfs")),
            StorageTier::SataSsd
        );
        assert_eq!(
            classify_block_device("server:/share", None, Some("nfs4")),
            StorageTier::NetworkFs
        );
    }

    #[test]
    fn probes_host_root_without_panicking() {
        let vol = probe_storage_volume(Path::new("/"));
        assert!(vol.est_read_mb_s > 0.0);
        assert_eq!(vol.rotational, vol.tier.is_rotational());
    }
}
