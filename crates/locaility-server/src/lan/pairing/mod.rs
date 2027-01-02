// crates/locaility-server/src/lan/pairing/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 Milestone 3: worker join requests, mutual X25519+Ed25519 SAS
//! handshake, isolated `0600` pending/credential/approved registries, admin
//! CLI & Dashboard approval/rejection, and temporary `_locaility-join._tcp.local.`
//! mDNS worker join announcements.

pub const PAIRING_TTL_S: u64 = 300;
pub const MAX_SAS_ATTEMPTS: u32 = 3;
pub const MAX_PENDING_GLOBAL: usize = 32;
pub const MAX_REQUESTS_PER_IP_PER_MIN: usize = 5;

pub mod audit;
pub mod protocol_http;
pub mod revocation;
pub mod sas_crypto;
pub mod store;
pub mod worker_join;
