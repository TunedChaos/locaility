// crates/locaility-core/src/hardware/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware detection, per-node capability drift snapshots, device targeting,
//! host workload assessment (`app_guard`), allocator diet bounds, and RAM/VRAM
//! resource probes.

#![allow(clippy::module_inception)]

pub mod app_guard;
pub mod app_identity;
pub mod device;
pub mod hardware;
pub mod hardware_caps;
pub mod hardware_caps_drift;
#[cfg(test)]
mod hardware_caps_tests;
pub mod hardware_live;
pub mod hardware_net;
pub mod hardware_storage;
pub mod mem_diet;
pub mod resources;
