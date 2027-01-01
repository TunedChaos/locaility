// gateway/src/hardware/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware detection, per-node capability drift, device targeting, allocator
//! diet bounds, and RAM/VRAM reserve gates.

#![allow(clippy::module_inception)]

pub(crate) mod device;
pub(crate) mod hardware;
pub(crate) mod hardware_caps;
pub(crate) mod hardware_caps_fleet;
#[cfg(test)]
mod hardware_caps_sched_tests;
#[cfg(test)]
mod hardware_caps_tests;
pub(crate) mod hardware_live;
pub(crate) mod hardware_net;
pub(crate) mod hardware_storage;
pub(crate) mod mem_diet;
pub(crate) mod reserve_gate;
pub(crate) mod resources;
