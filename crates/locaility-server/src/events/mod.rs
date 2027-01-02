// crates/locaility-server/src/events/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-process lifecycle event bus, SSE/WebSocket/wait HTTP surfaces, webhook
//! delivery, NDJSON Unix socket, and worker event pushers.

#![allow(clippy::module_inception)]

pub mod events;
pub mod events_admin;
pub mod events_http;
pub mod events_io;
pub mod events_node;
pub mod events_sched;
#[cfg(test)]
mod events_tests;
