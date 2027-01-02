// crates/locaility-server/src/admin/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin HTTP endpoints, dashboard handlers, OpenAPI/LLMs metadata, live view,
//! and history series.

#![allow(clippy::module_inception)]

pub mod admin;
pub mod admin_bench;
pub mod admin_energy;
#[cfg(test)]
mod admin_joint_arm_tests;
pub mod admin_licenses;
pub mod admin_monitor;
pub mod admin_node_models;
pub mod admin_plan;
pub mod admin_profiles;
pub mod admin_queue;
pub mod admin_scorecard_view;
pub mod admin_scorecard_view_facets;
pub mod admin_tasks;
pub mod dashboard;
pub mod dashboard_ws;
pub mod history;
pub mod history_routing;
pub mod live;
pub mod openapi;
