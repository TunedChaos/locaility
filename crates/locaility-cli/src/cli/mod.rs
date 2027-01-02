// crates/locaility-cli/src/cli/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-call CLI subcommand implementations (`locaility`, `llm-use`, `llm-ask`).

pub(crate) mod cli_ask;
pub(crate) mod cli_completions;
pub(crate) mod cli_db;
pub(crate) mod cli_entry;
pub(crate) mod cli_install;
pub(crate) mod cli_install_win;
pub(crate) mod cli_kit;
pub(crate) mod cli_node;
pub(crate) mod cli_node_pairing;
pub(crate) mod cli_pipe;
pub(crate) mod cli_plan;
pub(crate) mod cli_review;
pub(crate) mod cli_rules;
pub(crate) mod cli_run;
pub(crate) mod cli_run_unload;
pub(crate) mod cli_self_update;
pub(crate) mod cli_top;
pub(crate) mod cli_usage;
pub(crate) mod cli_use;
pub(crate) mod cli_wait;
#[cfg(test)]
mod loop_cancel_e2e_tests;
pub(crate) mod release_notes;
