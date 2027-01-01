// gateway/src/proxy/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI-compatible inference proxy, streaming forwarding, desktop app
//! contention guard, and adaptive EWMA load balancing.

#![allow(clippy::module_inception)]

pub(crate) mod app_guard;
#[cfg(test)]
mod app_guard_tests;
pub(crate) mod app_identity;
pub(crate) mod inflight_cancel;
pub(crate) mod lb;
#[cfg(test)]
mod loop_cancel_e2e_tests;
pub(crate) mod loop_guard;
pub(crate) mod proxy;
