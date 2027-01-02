// crates/locaility-server/src/scheduler/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slot scheduler, placement solver, model pools, runtime controller, idle
//! reaper, cooperative contention, and shared gateway `AppState`.

#![allow(clippy::module_inception)]

pub mod contention;
pub mod controller;
#[cfg(test)]
mod cpu_slot_tests;
pub mod hardware_caps_fleet;
#[cfg(test)]
mod hardware_caps_sched_tests;
pub mod placement;
pub mod pools;
pub mod reaper;
pub mod reserve_gate;
pub mod sched_admin;
pub mod sched_load_guard;
pub mod sched_nodes;
pub mod scheduler;
pub mod state;
