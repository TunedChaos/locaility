// gateway/src/profiles/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-model inference parameter profiles: built-in catalog, five-layer
//! resolution, request-time application (fill_missing, clamp, enforce),
//! per-model cloud pricing, local calibration, CLI, and /admin/profiles.

pub mod admin;
pub mod apply;
pub mod attestation;
pub mod calibrate;
pub mod catalog;
pub mod cli;
pub mod contribute;
pub mod model_intel;
pub mod model_intel_sources;
pub mod resolve;
pub mod sanitize;
mod sanitize_licensing;
mod sanitize_schema;
pub mod sync;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "registry_tests.rs"]
mod registry_tests;

pub use apply::{apply_to_chat_body, DEFAULT_MAX_TOKENS_FLOOR_ABOVE, PROFILE_HEADER};
pub use catalog::Catalog;
pub use locaility_core::shared_types::{
    ExecutionHints, ModelPricing, ModelProfileSpec, ParamBounds, ParamValues, ProfilePlanHint,
    ProfilePolicy, ProfilePosture, ResolvedProfile,
};
pub use resolve::{plan_hint_for_model, resolve_for_config, resolve_pricing};
