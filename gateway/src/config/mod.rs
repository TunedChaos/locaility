// gateway/src/config/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Layout planning and gateway-wide `locaility.db` schema migration & version
//! endpoints (building on `locaility_core::config`).

pub(crate) mod planner;
pub(crate) mod planner_sharded;
pub(crate) mod schema;
