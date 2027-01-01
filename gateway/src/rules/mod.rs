// gateway/src/rules/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local-first agent rule rendering, rule drift auditing, and git-tree
//! verification receipts.

#![allow(clippy::module_inception)]

pub(crate) mod rules;
pub(crate) mod rules_audit;
pub(crate) mod verify_receipt;
