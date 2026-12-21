// gateway/src/device.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Device targeting helpers for issue #27: resolving each slot's effective
//! device ("gpu" or "cpu"), checking model/slot device compatibility, and
//! matching "device:cpu"/"device:gpu" pins.

use crate::config::SlotConfig;

/// Resolve a configured slot's effective device. The slot's explicit `device`
/// override ("gpu" or "cpu") wins; otherwise a CPU-only hardware profile
/// defaults slots to "cpu" and every other profile to "gpu". Unknown or
/// missing profiles are treated as GPU-capable.
pub fn effective_device(slot: &SlotConfig, hardware_profile: &str) -> &'static str {
    if let Some(dev) = slot.device.as_deref().map(str::trim) {
        if dev.eq_ignore_ascii_case("cpu") {
            return "cpu";
        }
        if dev.eq_ignore_ascii_case("gpu") {
            return "gpu";
        }
    }
    if hardware_profile.eq_ignore_ascii_case("cpu") {
        "cpu"
    } else {
        "gpu"
    }
}

/// Whether a model's target device ("any", "cpu", or "gpu") is compatible
/// with a slot's effective device. "any" (or an empty value) fits everywhere.
pub fn model_fits_device(model_device: &str, slot_device: &str) -> bool {
    match model_device.trim().to_ascii_lowercase().as_str() {
        "" | "any" => true,
        dev => dev == slot_device,
    }
}

/// Whether a pin like "device:cpu" or "device:gpu" targets the slot's
/// effective device (issue #27). Any other pin string never matches here.
pub fn pin_targets_device(pin: &str, slot_device: &str) -> bool {
    match pin.strip_prefix("device:") {
        Some(dev) => dev.eq_ignore_ascii_case(slot_device),
        None => false,
    }
}

/// Whether the slot explicitly targets the CPU (`device: "cpu"`). Those slots
/// run on a dedicated per-slot CPU llama-server process (issue #27); slots
/// without an explicit device follow the hardware profile and stay on the
/// shared router.
pub fn explicit_cpu(slot: &SlotConfig) -> bool {
    slot.device
        .as_deref()
        .is_some_and(|d| d.trim().eq_ignore_ascii_case("cpu"))
}
