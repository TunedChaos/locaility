// crates/locaility-server/src/sharding/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mode B cross-node model sharding: RPC-first `--tensor-split` & layer range
//! planner (`split`), Mode A / Mode B scheduler mutual exclusion (`co_tenancy`),
//! and coordinator-side `llama-server --rpc` + `RpcTunnelForwarder` lifecycle (`orchestrator`).

pub mod co_tenancy;
pub mod distributed_exec;
pub mod health;
pub mod orchestrator;
pub mod split;
pub mod view;

#[cfg(test)]
mod control_ui_tests;
#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod m3_drop_tests;
#[cfg(test)]
mod m3_pool_failover_tests;
#[cfg(test)]
mod m3_tests;
#[cfg(test)]
mod m4_tests;
#[cfg(test)]
mod m5_fixtures;
#[cfg(test)]
mod m5_tests;
#[cfg(test)]
mod m6_tests;
#[cfg(test)]
mod tests;

pub use split::ShardPlan;
