// gateway/src/events/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-process lifecycle event bus, SSE/WebSocket/wait HTTP surfaces, webhook
//! delivery, NDJSON Unix socket, and worker event pushers.

#![allow(clippy::module_inception)]

pub(crate) mod events;
pub(crate) mod events_admin;
pub(crate) mod events_http;
pub(crate) mod events_io;
pub(crate) mod events_node;
pub(crate) mod events_sched;
#[cfg(test)]
mod events_tests;
