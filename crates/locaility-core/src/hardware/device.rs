// crates/locaility-core/src/hardware/device.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Device and 4-tier execution-mode targeting helpers: resolving each slot's
//! effective device ("gpu", "hybrid", "cpu", or "nvme"), checking model/slot
//! device compatibility, and matching "device:<tier>" pins.

use crate::config::{ExecutionMode, ModelSpec, SlotConfig};

/// Resolve a configured slot's effective device tier ("gpu", "hybrid", "cpu", or "nvme").
/// An explicit `execution_mode` (when not `Auto`) or `device` override wins;
/// otherwise a CPU-only hardware profile defaults slots to "cpu" and every
/// other profile to "gpu".
pub fn effective_device(slot: &SlotConfig, hardware_profile: &str) -> &'static str {
    if let Some(mode) = slot.execution_mode {
        match mode {
            ExecutionMode::Gpu => return "gpu",
            ExecutionMode::Hybrid => return "hybrid",
            ExecutionMode::Cpu => return "cpu",
            ExecutionMode::Nvme => return "nvme",
            ExecutionMode::Auto => {}
        }
    }
    if let Some(dev) = slot.device.as_deref().map(str::trim) {
        if dev.eq_ignore_ascii_case("cpu") {
            return "cpu";
        }
        if dev.eq_ignore_ascii_case("gpu") {
            return "gpu";
        }
        if dev.eq_ignore_ascii_case("hybrid") {
            return "hybrid";
        }
        if dev.eq_ignore_ascii_case("nvme") || dev.eq_ignore_ascii_case("disk") {
            return "nvme";
        }
    }
    if hardware_profile.eq_ignore_ascii_case("cpu") {
        "cpu"
    } else {
        "gpu"
    }
}

/// Canonical 4-tier hardware speed rank (`0` = fastest): `gpu < hybrid < cpu < nvme`.
pub fn device_tier_rank(device: &str) -> u8 {
    match device.trim().to_ascii_lowercase().as_str() {
        "gpu" => 0,
        "hybrid" => 1,
        "cpu" => 2,
        "nvme" | "disk" => 3,
        _ => 0,
    }
}

/// Resolve the effective 4-tier [`ExecutionMode`] for a `(ModelSpec, slot_device)` pair.
/// When `spec.execution_mode` is `Auto`, an explicit target `slot_device` (`gpu`,
/// `hybrid`, `cpu`, `nvme`) determines the arm mode so `allow_disk_offload: true`
/// models placed on a GPU or CPU slot still read and record their GPU/CPU scorecards.
pub fn resolve_arm_mode(spec: &ModelSpec, slot_device: &str) -> ExecutionMode {
    match spec.execution_mode {
        ExecutionMode::Auto => {
            let slot_trimmed = slot_device.trim();
            if !slot_trimmed.is_empty() && !slot_trimmed.eq_ignore_ascii_case("any") {
                ExecutionMode::parse(slot_trimmed).unwrap_or(ExecutionMode::Gpu)
            } else {
                match spec.effective_execution_mode() {
                    ExecutionMode::Auto => ExecutionMode::Gpu,
                    mode => mode,
                }
            }
        }
        explicit => explicit,
    }
}

/// Whether a model's target device ("any", "gpu", "hybrid", "cpu", or "nvme")
/// is compatible with a slot's effective device.
pub fn model_fits_device(model_device: &str, slot_device: &str) -> bool {
    let slot_norm = slot_device.trim().to_ascii_lowercase();
    match model_device.trim().to_ascii_lowercase().as_str() {
        "" | "any" => true,
        "hybrid" => matches!(slot_norm.as_str(), "hybrid" | "gpu"),
        "nvme" | "disk" => true,
        dev => dev == slot_norm,
    }
}

/// Whether a pin like "device:cpu", "device:gpu", "device:hybrid", or "device:nvme"
/// targets the slot's effective device.
pub fn pin_targets_device(pin: &str, slot_device: &str) -> bool {
    match pin.strip_prefix("device:") {
        Some(dev) => dev.eq_ignore_ascii_case(slot_device),
        None => false,
    }
}

/// Whether the slot explicitly targets pure CPU execution (`device: "cpu"` or
/// `execution_mode: "cpu"`).
pub fn explicit_cpu(slot: &SlotConfig) -> bool {
    slot.execution_mode == Some(ExecutionMode::Cpu)
        || slot
            .device
            .as_deref()
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("cpu"))
}

/// Whether a slot runs in its own isolated backend process (`cpu`, `hybrid`, `nvme`,
/// or a per-slot `runtime` / `server_bin` override) instead of sharing the single
/// GPU `llama-server` router.
pub fn isolated_slot(slot: &SlotConfig) -> bool {
    slot.is_sharded()
        || explicit_cpu(slot)
        || matches!(
            slot.execution_mode,
            Some(ExecutionMode::Hybrid | ExecutionMode::Nvme)
        )
        || slot.device.as_deref().is_some_and(|d| {
            let t = d.trim();
            t.eq_ignore_ascii_case("hybrid")
                || t.eq_ignore_ascii_case("nvme")
                || t.eq_ignore_ascii_case("disk")
        })
        || slot
            .runtime
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || slot
            .server_bin
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_four_tier_slot_devices_and_compatibility() {
        let mut s = SlotConfig::default();
        assert_eq!(effective_device(&s, "llamacpp-single"), "gpu");
        assert_eq!(effective_device(&s, "cpu"), "cpu");

        s.device = Some("hybrid".into());
        assert_eq!(effective_device(&s, "llamacpp-single"), "hybrid");
        assert!(isolated_slot(&s));
        assert!(model_fits_device("hybrid", "hybrid"));
        assert!(model_fits_device("hybrid", "gpu"));
        assert!(!model_fits_device("hybrid", "cpu"));

        s.execution_mode = Some(ExecutionMode::Nvme);
        assert_eq!(effective_device(&s, "llamacpp-single"), "nvme");
        assert!(pin_targets_device("device:nvme", "nvme"));
        assert!(model_fits_device("nvme", "gpu"));
        assert!(model_fits_device("nvme", "nvme"));
    }

    #[test]
    fn allow_disk_offload_auto_mode_follows_target_slot_device_tier() {
        let offload_auto = ModelSpec {
            allow_disk_offload: true,
            execution_mode: ExecutionMode::Auto,
            ..ModelSpec::default()
        };
        assert_eq!(resolve_arm_mode(&offload_auto, "gpu"), ExecutionMode::Gpu);
        assert_eq!(resolve_arm_mode(&offload_auto, "cpu"), ExecutionMode::Cpu);
        assert_eq!(
            resolve_arm_mode(&offload_auto, "hybrid"),
            ExecutionMode::Hybrid
        );
        assert_eq!(resolve_arm_mode(&offload_auto, "nvme"), ExecutionMode::Nvme);
        assert_eq!(resolve_arm_mode(&offload_auto, ""), ExecutionMode::Nvme);

        let explicit_nvme = ModelSpec {
            allow_disk_offload: true,
            execution_mode: ExecutionMode::Nvme,
            ..ModelSpec::default()
        };
        assert_eq!(resolve_arm_mode(&explicit_nvme, "gpu"), ExecutionMode::Nvme);
    }
}
