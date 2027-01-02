// crates/locaility-server/src/node/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Distributed worker daemon (`locaility-node`), HMAC request signing, health
//! monitoring, discovery, model staging, and Mode B AEAD RPC shard tunneling.

#![allow(clippy::module_inception)]

pub mod node;
pub mod node_busy;
pub mod node_control;
pub mod node_control_ops;
#[cfg(test)]
mod node_control_tests;
pub mod node_discovery;
pub mod node_distributed;
pub mod node_energy;
#[cfg(test)]
mod node_energy_tests;
pub mod node_failover;
pub mod node_handlers;
pub mod node_health;
pub mod node_lan;
pub mod node_models;
pub mod node_rpc;
#[cfg(test)]
mod node_rpc_tests;
pub mod node_staging;
pub mod node_view;
pub mod rpc_tunnel;
pub mod staging;
