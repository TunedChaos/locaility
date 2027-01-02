// crates/locaility-cli/src/cli/cli_entry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-call executable basename (`argv[0]`) and subcommand routing for the
//! unified `locaility-gateway` binary (`locaility`, `locaility-node`,
//! `llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`).

pub(crate) use locaility_core::cli_primitives::{
    default_state_dir, dispatch_mode, gateway_worker_threads,
};
