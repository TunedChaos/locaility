// gateway/src/http/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Outbound HTTP/TLS client helpers, Host/Origin/Content-Type security guards,
//! structured gateway errors, JSON depth safety, and secret redaction.

pub(crate) mod error;
pub(crate) mod error_slice;
pub(crate) mod http_client;
pub(crate) mod http_security;
pub(crate) mod safe_json;
pub(crate) mod sanitize;
pub(crate) mod secrets;
