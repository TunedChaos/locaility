// gateway/src/lan/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 Milestone 1: coordinator identity, encrypted LAN listener
//! foundation, and opt-in mDNS/DNS-SD advertisement (`_locaility._tcp.local.`).

pub const SERVICE_COORDINATOR: &str = "_locaility._tcp.local.";
//TODO(issue-168-m3): used by worker join mDNS announcement in Milestone 3.
#[allow(dead_code)]
pub const SERVICE_WORKER_JOIN: &str = "_locaility-join._tcp.local.";
//TODO(issue-168-m2): used by client coordinator discovery cache in Milestone 2.
#[allow(dead_code)]
pub const DISCOVERY_PROTO_VERSION: &str = "1";
pub const TRANSPORT_PROTO_AEAD: &str = "lan-aead-v1";
pub const UPGRADE_LAN_PROTOCOL: &str = "locaility-lan-v1";
pub const DEFAULT_LAN_PORT: u16 = 18769;
pub const DEFAULT_MDNS_TTL_S: u32 = 120;

/// The "gateway.lan" block (issue #168): opt-in authenticated encrypted LAN
/// listener and mDNS coordinator advertisement. Every field defaults to the
/// safe off/loopback posture: nothing opens or advertises without opt-in.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct LanGatewayConfig {
    /// Master switch for the LAN listener. False keeps the gateway loopback-only.
    pub enabled: bool,
    /// Bind address for the LAN listener; loopback admin stays on `gateway.host`.
    pub host: String,
    /// TCP port for the LAN listener (default 18769).
    pub port: u16,
    /// Opt in to `_locaility._tcp.local.` mDNS advertisement.
    pub advertise: bool,
    /// Optional human-readable instance display name (sanitized, <= 63 chars).
    pub display_name: Option<String>,
    /// Optional explicit host label for SRV/A records; defaults to hostname.
    pub advertise_host: Option<String>,
    /// Explicit LAN interface names; empty auto-selects private/link-local ones.
    pub interfaces: Vec<String>,
    /// Extra CIDRs (beyond RFC 1918/4193/3927/100.64.0.0/10) trusted as local.
    pub allowed_cidrs: Vec<String>,
}

impl Default for LanGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "0.0.0.0".to_string(),
            port: DEFAULT_LAN_PORT,
            advertise: false,
            display_name: None,
            advertise_host: None,
            interfaces: Vec::new(),
            allowed_cidrs: Vec::new(),
        }
    }
}

pub mod cli;
pub mod dns_wire;
pub mod identity;
pub mod mdns;
pub mod net_ifaces;
pub mod runtime;
pub mod transport;

#[cfg(test)]
mod tests;
