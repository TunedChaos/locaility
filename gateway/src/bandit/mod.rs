// gateway/src/bandit/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Thompson-sampling bandit, model selector, priors, and routing strategies.

#![allow(clippy::module_inception)]

pub(crate) mod bandit;
pub(crate) mod bandit_facets;
pub(crate) mod bandit_joint;
pub(crate) mod bandit_priors;
pub(crate) mod bandit_rightsize;
pub(crate) mod optimization;
pub(crate) mod selector;
pub(crate) mod strategy;
pub(crate) mod strategy_history;
pub(crate) mod strategy_hybrid;
