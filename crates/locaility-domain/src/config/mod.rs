// crates/locaility-domain/src/config/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware-to-slot topology planning (`planner`, `planner_sharded`) and
//! multi-subsystem `locaility.db` SQLite schema migration (`schema`).

pub mod planner;
pub mod planner_sharded;
pub mod schema;
