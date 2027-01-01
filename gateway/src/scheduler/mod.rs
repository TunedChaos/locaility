// gateway/src/scheduler/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slot scheduler, placement solver, model pools, runtime controller, idle
//! reaper, cooperative contention, and shared gateway `AppState`.

#![allow(clippy::module_inception)]

pub(crate) mod contention;
pub(crate) mod controller;
#[cfg(test)]
mod cpu_slot_tests;
pub(crate) mod hardware_caps_fleet;
#[cfg(test)]
mod hardware_caps_sched_tests;
pub(crate) mod placement;
pub(crate) mod pools;
pub(crate) mod reaper;
pub(crate) mod reserve_gate;
pub(crate) mod sched_admin;
pub(crate) mod sched_load_guard;
pub(crate) mod sched_nodes;
pub(crate) mod scheduler;
pub(crate) mod state;
