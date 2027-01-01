// gateway/src/config/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gateway configuration parsing, normalization, schema versions, layout
//! planning, and deterministic slot identity/migration.

#![allow(clippy::module_inception)]

pub(crate) mod config;
pub(crate) mod config_normalize;
pub(crate) mod planner;
pub(crate) mod planner_sharded;
pub(crate) mod schema;
pub(crate) mod slot_identity;
pub(crate) mod slot_migration;
