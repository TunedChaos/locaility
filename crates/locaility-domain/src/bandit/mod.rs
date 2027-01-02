// crates/locaility-domain/src/bandit/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Thompson-sampling bandit, model selector, priors, and routing strategies.

#![allow(clippy::module_inception)]

pub mod bandit;
pub mod bandit_facets;
pub mod bandit_joint;
pub mod bandit_priors;
pub mod bandit_rightsize;
pub mod optimization;
pub mod selector;
pub mod strategy;
pub mod strategy_history;
pub mod strategy_hybrid;
