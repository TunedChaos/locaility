// gateway/src/scorecard/fingerprint.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic hardware + runtime fingerprint derivation for empirical scorecards.
//!
//! Changes to backend runtime (`llamacpp`, `vllm`, `mlx`), GPU vendor/model/VRAM,
//! or host RAM capacity bucket yield a distinct fingerprint so stale posteriors
//! from older hardware or runtimes trigger Tier 3 failover until re-calibrated.

use std::collections::BTreeMap;

use crate::config::Config;
use crate::hardware::{HardwareInfo, GIB};
use crate::node_transport::Sha256Hasher;
use crate::selector::SlotSnapshot;

/// Compute a compact deterministic fingerprint (`fp_<16hex>`) from runtime and
/// either verified `HardwareInfo` or configured slot topology.
pub fn compute_hardware_fingerprint(
    runtime: &str,
    info: Option<&HardwareInfo>,
    node_slots: &[&SlotSnapshot],
) -> String {
    let norm_rt = {
        let t = runtime.trim().to_ascii_lowercase();
        if t.is_empty() {
            "static".to_string()
        } else {
            t
        }
    };

    let mut canonical = format!("v1|rt={norm_rt}");
    if let Some(hw) = info.filter(|h| h.ram_total_bytes > 0 || !h.gpus.is_empty()) {
        let prof = hw.profile.trim().to_ascii_lowercase();
        let ram_gib_bucket = hw.ram_total_bytes / GIB;
        let mut gpu_parts: Vec<String> = hw
            .gpus
            .iter()
            .map(|g| {
                format!(
                    "{}:{}:{}",
                    g.vendor.trim().to_ascii_lowercase(),
                    g.name.trim().to_ascii_lowercase(),
                    // Bucket VRAM to 256 MiB granularity so minor driver reserve jitter is stable.
                    g.vram_total_mib / 256
                )
            })
            .collect();
        gpu_parts.sort();
        canonical.push_str(&format!(
            "|prof={prof}|ram_gib={ram_gib_bucket}|gpus={}",
            gpu_parts.join(",")
        ));
    } else {
        let mut slot_parts: Vec<String> = node_slots
            .iter()
            .map(|s| {
                let tenths = (s.memory_gib.max(0.0) * 10.0).round() as u64;
                format!("{}:{tenths}", s.device.trim().to_ascii_lowercase())
            })
            .collect();
        slot_parts.sort();
        canonical.push_str(&format!("|slots={}", slot_parts.join(",")));
    }

    let mut hasher = Sha256Hasher::new();
    hasher.update(canonical.as_bytes());
    let hex = hasher.finalize_hex();
    let short = hex.get(..16).unwrap_or(&hex);
    format!("fp_{short}")
}

/// Resolve the active hardware fingerprint for the local host.
/// Under `"static"` runtime (unless `LOCAILITY_HARDWARE_JSON` is set), derives
/// the fingerprint from configured local slot topology so tests stay hermetic.
pub fn local_hardware_fingerprint(cfg: &Config, slots: &[SlotSnapshot]) -> String {
    let local_slots: Vec<&SlotSnapshot> =
        slots.iter().filter(|s| s.norm_node() == "local").collect();
    let hw_env_set = std::env::var("LOCAILITY_HARDWARE_JSON")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let hw_info = if cfg.runtime != "static" || hw_env_set {
        crate::hardware::detect_info().ok()
    } else {
        None
    };
    if !local_slots.is_empty() || hw_info.is_some() {
        return compute_hardware_fingerprint(&cfg.runtime, hw_info.as_ref(), &local_slots);
    }
    // Fallback to configured `cfg.slots` when live slot snapshots were not supplied.
    let synth: Vec<SlotSnapshot> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == "local")
        .map(|s| SlotSnapshot {
            name: s.name.clone(),
            memory_gib: s.memory_gib,
            device: s.device.clone().unwrap_or_else(|| "gpu".to_string()),
            node: "local".to_string(),
            ..SlotSnapshot::default()
        })
        .collect();
    let synth_refs: Vec<&SlotSnapshot> = synth.iter().collect();
    compute_hardware_fingerprint(&cfg.runtime, None, &synth_refs)
}

/// Build a `node_id -> hardware_fingerprint` map covering every node present in `slots`
/// (plus `"local"`), incorporating any remote fingerprints synced from `/health`.
pub fn build_node_fingerprints(
    cfg: &Config,
    slots: &[SlotSnapshot],
    remote_overrides: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("local".to_string(), local_hardware_fingerprint(cfg, slots));

    let mut remote_nodes: BTreeMap<&str, Vec<&SlotSnapshot>> = BTreeMap::new();
    for s in slots {
        let n = s.norm_node();
        if n != "local" {
            remote_nodes.entry(n).or_default().push(s);
        }
    }
    for (node, node_slots) in remote_nodes {
        if let Some(fp) = remote_overrides
            .and_then(|m| m.get(node))
            .filter(|s| !s.trim().is_empty())
        {
            map.insert(node.to_string(), fp.clone());
        } else {
            map.insert(
                node.to_string(),
                compute_hardware_fingerprint(&cfg.runtime, None, &node_slots),
            );
        }
    }
    if let Some(overrides) = remote_overrides {
        for (node, fp) in overrides {
            if !fp.trim().is_empty() {
                map.entry(node.clone()).or_insert_with(|| fp.clone());
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{build_node_fingerprints, compute_hardware_fingerprint};
    use crate::config::Config;
    use crate::hardware::{GpuInfo, HardwareInfo, GIB};
    use crate::selector::SlotSnapshot;

    fn gpu(vendor: &str, name: &str, vram_mib: u64) -> GpuInfo {
        GpuInfo {
            vendor: vendor.to_string(),
            index: 0,
            name: name.to_string(),
            vram_total_mib: vram_mib,
            vram_free_mib: vram_mib,
            unified: Some(false),
        }
    }

    fn hw(gpus: Vec<GpuInfo>) -> HardwareInfo {
        HardwareInfo {
            profile: "llamacpp".to_string(),
            ram_total_bytes: 64 * GIB,
            gpus,
            ..HardwareInfo::default()
        }
    }

    #[test]
    fn multi_gpu_order_is_invariant() {
        let a = hw(vec![
            gpu("nvidia", "rtx 4090", 24564),
            gpu("amd", "rx 7900 xtx", 24576),
        ]);
        let mut b = a.clone();
        b.gpus.reverse();
        assert_eq!(
            compute_hardware_fingerprint("llamacpp", Some(&a), &[]),
            compute_hardware_fingerprint("llamacpp", Some(&b), &[])
        );
    }

    #[test]
    fn vram_jitter_within_256_mib_bucket_is_stable() {
        let base = hw(vec![gpu("nvidia", "rtx 4090", 24564)]);
        // 24564 / 256 = 95; driver-reserve jitter up to 24575 stays in bucket 95.
        let jitter = hw(vec![gpu("nvidia", "rtx 4090", 24575)]);
        assert_eq!(
            compute_hardware_fingerprint("llamacpp", Some(&base), &[]),
            compute_hardware_fingerprint("llamacpp", Some(&jitter), &[])
        );
        // 24576 / 256 = 96: crossing the bucket boundary must change the fingerprint.
        let crossed = hw(vec![gpu("nvidia", "rtx 4090", 24576)]);
        assert_ne!(
            compute_hardware_fingerprint("llamacpp", Some(&base), &[]),
            compute_hardware_fingerprint("llamacpp", Some(&crossed), &[])
        );
    }

    #[test]
    fn runtime_case_whitespace_and_empty_normalize() {
        let info = hw(vec![gpu("nvidia", "rtx 4090", 24564)]);
        let canonical = compute_hardware_fingerprint("llamacpp", Some(&info), &[]);
        assert_eq!(
            canonical,
            compute_hardware_fingerprint("  LLAMACPP  ", Some(&info), &[])
        );
        assert_eq!(
            canonical,
            compute_hardware_fingerprint("LlAmAcPp", Some(&info), &[])
        );
        // Empty or whitespace-only runtime falls back to the "static" fingerprint.
        let static_fp = compute_hardware_fingerprint("static", Some(&info), &[]);
        assert_eq!(
            static_fp,
            compute_hardware_fingerprint("", Some(&info), &[])
        );
        assert_eq!(
            static_fp,
            compute_hardware_fingerprint("   ", Some(&info), &[])
        );
        // A real runtime must differ from the "static" fallback.
        assert_ne!(canonical, static_fp);
    }

    #[test]
    fn build_node_fingerprints_remote_overrides_take_precedence() {
        let cfg = Config::default();
        let slots = vec![
            SlotSnapshot {
                name: "gpu0".to_string(),
                memory_gib: 24.0,
                device: "gpu".to_string(),
                node: "local".to_string(),
                ..SlotSnapshot::default()
            },
            SlotSnapshot {
                name: "gpu1".to_string(),
                memory_gib: 24.0,
                device: "gpu".to_string(),
                node: "worker-1".to_string(),
                ..SlotSnapshot::default()
            },
        ];
        // Without overrides, worker-1 receives a locally computed fingerprint.
        let no_ovr = build_node_fingerprints(&cfg, &slots, None);
        let computed_worker = no_ovr["worker-1"].clone();
        assert!(computed_worker.starts_with("fp_"));

        // A non-empty remote override wins over the computed fingerprint.
        let mut ovr = BTreeMap::new();
        ovr.insert("worker-1".to_string(), "fp_remote_synced".to_string());
        let with_ovr = build_node_fingerprints(&cfg, &slots, Some(&ovr));
        assert_eq!(with_ovr["worker-1"], "fp_remote_synced");
        // The local entry is unaffected by a remote override.
        assert_eq!(with_ovr["local"], no_ovr["local"]);

        // A blank override is ignored and falls back to the computed fingerprint.
        let mut blank = BTreeMap::new();
        blank.insert("worker-1".to_string(), "   ".to_string());
        let with_blank = build_node_fingerprints(&cfg, &slots, Some(&blank));
        assert_eq!(with_blank["worker-1"], computed_worker);
    }
}
