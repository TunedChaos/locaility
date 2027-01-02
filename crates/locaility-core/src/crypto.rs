// crates/locaility-core/src/crypto.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust cryptographic and secret-file primitives (`sha256`, `hmac_sha256`,
//! `hex_encode`, `constant_time_eq`, `parse_tokens`, and `.env` key extraction).

pub use crate::node_auth::{constant_time_eq, parse_tokens};
pub use crate::node_transport::{hex_encode, hmac_sha256, sha256, sha256_hex, Sha256Hasher};

/// Parse one `KEY=VALUE` line from a private `.env` text buffer without printing
/// or logging secret values.
pub fn env_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let t = line.trim();
        if t.starts_with('#') {
            return None;
        }
        t.strip_prefix(key)
            .and_then(|rest| rest.strip_prefix('='))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Generate 32 cryptographic random bytes formatted as 64 lowercase hex chars.
/// Fails closed if the OS CSPRNG is unavailable.
pub fn generate_hex_token_32b() -> Result<String, String> {
    let mut buf = [0u8; 32];
    crate::slot_identity::fill_os_csprng(&mut buf)?;
    let mut out = String::with_capacity(64);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}
