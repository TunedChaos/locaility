// crates/locaility-server/src/node/rpc_tunnel/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-port authenticated HTTP/1.1 Upgrade tunnel (`locaility-rpc-v1`) with
//! pure-Rust RFC 8439 ChaCha20-Poly1305 AEAD framing and dead-peer heartbeats.

pub mod chacha20poly1305;
pub mod client;
pub mod protocol;
pub mod server;

#[cfg(test)]
mod tests;
