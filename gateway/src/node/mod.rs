// gateway/src/node/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Distributed worker daemon (`locaility-node`), HMAC request signing, health
//! monitoring, discovery, model staging, and Mode B AEAD RPC shard tunneling.

#![allow(clippy::module_inception)]

pub(crate) mod node;
pub(crate) mod node_auth;
pub(crate) mod node_busy;
pub(crate) mod node_control;
pub(crate) mod node_control_ops;
#[cfg(test)]
mod node_control_tests;
pub(crate) mod node_discovery;
pub(crate) mod node_distributed;
pub(crate) mod node_energy;
#[cfg(test)]
mod node_energy_tests;
pub(crate) mod node_failover;
pub(crate) mod node_handlers;
pub(crate) mod node_health;
pub(crate) mod node_models;
pub(crate) mod node_rpc;
#[cfg(test)]
mod node_rpc_tests;
pub(crate) mod node_staging;
pub(crate) mod node_transport;
pub(crate) mod node_view;
pub(crate) mod rpc_tunnel;
pub(crate) mod staging;
