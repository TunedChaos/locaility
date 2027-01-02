// crates/locaility-core/src/lib.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Foundational configuration, schema, crypto, hardware, HTTP, SQLite, queue,
//! secrets, and licensing primitives for LocAIlity.

pub mod cli_primitives;
pub mod clock;
#[path = "config/mod.rs"]
pub mod config_group;
pub mod crypto;
pub mod db_pragmas;
pub mod fs_paths;
#[path = "hardware/mod.rs"]
pub mod hardware_group;
#[path = "http/mod.rs"]
pub mod http_group;
pub mod kit;
pub mod licensing;
pub mod node_auth;
pub mod node_transport;
pub mod queue_store;
pub mod scrub;
pub mod secrets_store;
pub mod version;

pub use config_group::{
    config, config_normalize, schema_core as schema, shared_types, slot_identity, slot_migration,
};
pub use hardware_group::{
    app_guard, app_identity, device, hardware, hardware_caps, hardware_caps_drift, hardware_live,
    hardware_net, hardware_storage, mem_diet, resources,
};
pub use http_group::{error, error_slice, http_client, safe_json, sanitize, secrets};

#[doc(hidden)]
pub mod lan {
    pub use crate::shared_types::{LanGatewayConfig, DEFAULT_LAN_PORT};
}
