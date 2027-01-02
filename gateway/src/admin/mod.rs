// gateway/src/admin/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin HTTP endpoints, dashboard handlers, OpenAPI/LLMs metadata, live view,
//! and history series.

#![allow(clippy::module_inception)]

pub(crate) mod admin;
pub(crate) mod admin_bench;
pub(crate) mod admin_energy;
pub(crate) mod admin_licenses;
pub(crate) mod admin_monitor;
pub(crate) mod admin_node_models;
pub(crate) mod admin_plan;
pub(crate) mod admin_profiles;
pub(crate) mod admin_queue;
pub(crate) mod admin_scorecard_view;
pub(crate) mod admin_scorecard_view_facets;
pub(crate) mod admin_tasks;
pub(crate) mod dashboard;
pub(crate) mod dashboard_ws;
pub(crate) mod history;
pub(crate) mod history_routing;
pub(crate) mod live;
pub(crate) mod openapi;
