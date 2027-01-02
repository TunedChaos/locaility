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

/// Resolve a non-empty bearer token from the named environment variable.
pub fn configured_token(env_name: &str) -> Option<String> {
    std::env::var(env_name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Compute streaming SHA-256 digest of a file on disk with O(1) memory.
pub fn sha256_file(path: &std::path::Path) -> Result<(String, u64), String> {
    use std::io::Read;
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_encode(&hasher.finalize()), total))
}

/// Look up an exact filename in a GNU/BSD `SHA256SUMS` manifest and return its
/// lowercase 64-hex-character digest.
pub fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = line
            .split_once("  ")
            .or_else(|| line.split_once(" *"))
            .or_else(|| line.split_once('\t'))
        else {
            continue;
        };
        let digest = digest.trim();
        let name = rest.trim().trim_start_matches('*');
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if name == filename {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}
