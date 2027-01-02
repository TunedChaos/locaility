// crates/locaility-core/src/http/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core HTTP client, OpenAI-shaped error responses, depth-bounded JSON
//! deserialization, prompt sanitization, and secret scrubbing.

pub mod error;
pub mod error_slice;
pub mod http_client;
pub mod safe_json;
pub mod sanitize;
pub mod secrets;
