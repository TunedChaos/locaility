// crates/locaility-core/src/config/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core gateway configuration parsing, normalization, schema versions, shared
//! model/pool/load-balancing types, and deterministic slot identity/migration.

#![allow(clippy::module_inception)]

pub mod config;
pub mod config_normalize;
pub mod schema_core;
pub mod shared_types;
pub mod slot_identity;
pub mod slot_migration;
