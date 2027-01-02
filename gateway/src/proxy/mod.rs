// gateway/src/proxy/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI-compatible inference proxy, streaming forwarding, and adaptive EWMA
//! load balancing.

#![allow(clippy::module_inception)]

pub(crate) mod inflight_cancel;
pub(crate) mod lb;
pub(crate) mod live_queue_track;
#[cfg(test)]
mod loop_cancel_e2e_tests;
pub(crate) mod loop_guard;
pub(crate) mod proxy;
pub(crate) mod strategy_proxy;
