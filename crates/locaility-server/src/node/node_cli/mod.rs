// crates/locaility-server/src/node/node_cli/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reusable worker-node CRUD, OpenSSH provisioning/rotation, and mode-`0600`
//! token file helpers shared by `locaility node` (`crate::cli_node`),
//! `control::nodes_api` / `control::remote_node_exec`, and `locaility_node` MCP.

pub mod crud;
pub mod env_file;
pub mod sharding_ssh;
pub mod ssh;
#[cfg(test)]
mod tests;
