// crates/locaility-server/src/lan/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 Milestone 1: coordinator identity, encrypted LAN listener
//! foundation, and opt-in mDNS/DNS-SD advertisement (`_locaility._tcp.local.`).

pub const SERVICE_COORDINATOR: &str = "_locaility._tcp.local.";
//TODO(issue-168-m3): used by worker join mDNS announcement in Milestone 3.
#[allow(dead_code)]
pub const SERVICE_WORKER_JOIN: &str = "_locaility-join._tcp.local.";
pub const DISCOVERY_PROTO_VERSION: &str = "1";
pub const TRANSPORT_PROTO_AEAD: &str = "lan-aead-v1";
pub const UPGRADE_LAN_PROTOCOL: &str = "locaility-lan-v1";
pub const DEFAULT_MDNS_TTL_S: u32 = 120;
pub use locaility_core::shared_types::{LanGatewayConfig, DEFAULT_LAN_PORT};

pub mod admin_api;
pub mod ask_bridge;
pub mod cli;
pub mod cli_client;
pub mod cli_it_render;
pub mod client_store;
pub mod dns_wire;
pub mod failover;
pub mod forwarder;
pub mod identity;
pub mod it_discovery;
pub mod mdns;
pub mod net_ifaces;
pub mod resolver;
pub mod runtime;
pub mod transport;

#[cfg(test)]
mod tests;
