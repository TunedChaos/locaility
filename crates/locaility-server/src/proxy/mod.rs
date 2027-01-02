// crates/locaility-server/src/proxy/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI-compatible inference proxy, streaming forwarding, and adaptive EWMA
//! load balancing.

#![allow(clippy::module_inception)]

pub mod inflight_cancel;
pub mod lb;
pub mod live_queue_track;
#[cfg(test)]
mod loop_cancel_e2e_tests;
pub mod loop_guard;
pub mod proxy;
pub mod strategy_proxy;
