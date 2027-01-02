// gateway/src/db/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Database maintenance/compaction, usage metering, and persistent multi-round
//! task holds (building on `locaility_core::db_pragmas`).

pub(crate) mod db_maint;
pub(crate) mod db_ops;
pub(crate) mod task_holds;
pub(crate) mod usage;
pub(crate) mod usage_actors;
