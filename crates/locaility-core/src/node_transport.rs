// crates/locaility-core/src/node_transport.rs
//! Transport security for node traffic (issue #5): HMAC-SHA256 request signing,
//! replay protection, and node URL transport validation. Zero new crates:
//! SHA-256 (FIPS 180-4) and HMAC-SHA256 (RFC 2104) are implemented here.
//! Exact parity with src/locaility/node_transport.py.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;

use crate::config::is_loopback_host;
use crate::node_auth::{constant_time_eq, parse_tokens};

/// Header carrying the request timestamp (Unix seconds, decimal string).
pub const HEADER_TIMESTAMP: &str = "x-locaility-timestamp";
/// Header carrying the unique per-request nonce (32 lowercase hex chars).
pub const HEADER_NONCE: &str = "x-locaility-nonce";
/// Header carrying the signature: "v1=<64-char lowercase hex>".
pub const HEADER_SIGNATURE: &str = "x-locaility-signature";
/// Maximum allowed clock skew between coordinator and worker, in seconds.
pub const DEFAULT_MAX_SKEW_S: i64 = 300;
/// Replay cache bound: oldest entries are evicted beyond this many nonces.
pub const MAX_REPLAY_ENTRIES: usize = 10_000;
/// Signature scheme prefix.
pub const SIGNATURE_PREFIX: &str = "v1=";

/// Current Unix time in seconds (0 if the system clock is before the epoch).
pub fn now_unix_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// SHA-256 (FIPS 180-4), pure Rust, no crates.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const SHA256_BLOCK: usize = 64;

const SHA256_INIT: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Incremental streaming SHA-256 (FIPS 180-4) with O(1) memory overhead.
pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; SHA256_BLOCK],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buf: [0u8; SHA256_BLOCK],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (SHA256_BLOCK - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == SHA256_BLOCK {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= SHA256_BLOCK {
            Self::compress(&mut self.state, &data[..SHA256_BLOCK]);
            data = &data[SHA256_BLOCK..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..SHA256_BLOCK].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = [0u8; 32];
        for i in 0..8 {
            out[4 * i..4 * i + 4].copy_from_slice(&self.state[i].to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        hex_encode(&self.finalize())
    }

    fn compress(h: &mut [u32; 8], chunk: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
}

/// SHA-256 digest of `data` (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

/// SHA-256 of `data` as 64 lowercase hex chars.
pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256(data))
}
// HMAC-SHA256 (RFC 2104), built on the SHA-256 above.

/// HMAC-SHA256 of `msg` under `key` (RFC 2104). Keys longer than the block
/// size are hashed first; shorter keys are zero-padded to the block size.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let key_block: Vec<u8> = if key.len() > SHA256_BLOCK {
        sha256(key).to_vec()
    } else {
        key.to_vec()
    };
    let mut padded = [0u8; SHA256_BLOCK];
    padded[..key_block.len()].copy_from_slice(&key_block);
    let mut i_pad = [0x36u8; SHA256_BLOCK];
    let mut o_pad = [0x5cu8; SHA256_BLOCK];
    for i in 0..SHA256_BLOCK {
        i_pad[i] ^= padded[i];
        o_pad[i] ^= padded[i];
    }
    let mut inner_input = Vec::with_capacity(SHA256_BLOCK + msg.len());
    inner_input.extend_from_slice(&i_pad);
    inner_input.extend_from_slice(msg);
    let inner = sha256(&inner_input);
    let mut outer_input = Vec::with_capacity(SHA256_BLOCK + 32);
    outer_input.extend_from_slice(&o_pad);
    outer_input.extend_from_slice(&inner);
    sha256(&outer_input)
}

/// The canonical request string that gets signed when the body SHA-256 hex
/// digest is already known (supports streaming binary transfers without buffering).
pub fn canonical_request_with_hash(
    method: &str,
    path_and_query: &str,
    timestamp: &str,
    nonce: &str,
    body_sha256_hex: &str,
) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        path_and_query,
        timestamp,
        nonce,
        body_sha256_hex
    )
}

/// The canonical request string that gets signed:
/// "METHOD\npath?query\ntimestamp\nnonce\nsha256_hex(body)".
#[cfg(test)]
pub fn canonical_request(
    method: &str,
    path_and_query: &str,
    timestamp: &str,
    nonce: &str,
    body: &[u8],
) -> String {
    canonical_request_with_hash(method, path_and_query, timestamp, nonce, &sha256_hex(body))
}

/// Extract "path?query" (fragment stripped) from an absolute URL for
/// canonicalization. A URL with no path canonicalizes to "/".
pub fn url_path_and_query(url: &str) -> String {
    let (_, rest) = url.split_once("://").unwrap_or(("", url));
    let start = rest.find('/').unwrap_or(rest.len());
    let pq = &rest[start..];
    let pq = match pq.find('#') {
        Some(i) => &pq[..i],
        None => pq,
    };
    if pq.is_empty() {
        "/".to_string()
    } else {
        pq.to_string()
    }
}

/// Generate a 32-char lowercase hex nonce: 16 bytes from /dev/urandom on
/// Unix, falling back to a mix of RandomState, SystemTime, and a process
/// counter where that fails.
pub fn generate_nonce() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        use std::io::Read;
        if std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .is_ok()
        {
            return hex_encode(&bytes);
        }
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut h1 = RandomState::new().build_hasher();
    h1.write_usize(nanos as usize);
    h1.write_usize(COUNTER.fetch_add(1, Ordering::Relaxed) as usize);
    let v1 = h1.finish();
    let mut h2 = RandomState::new().build_hasher();
    h2.write_usize(v1 as usize);
    h2.write_usize((v1.rotate_left(17) ^ nanos) as usize);
    let v2 = h2.finish();
    bytes[..8].copy_from_slice(&v1.to_ne_bytes());
    bytes[8..].copy_from_slice(&v2.to_ne_bytes());
    hex_encode(&bytes)
}

/// Build the three signature headers for an outgoing coordinator request
/// given a precomputed lowercase hex SHA-256 body digest.
pub fn signed_request_headers_with_hash(
    method: &str,
    url: &str,
    body_sha256_hex: &str,
    key: &str,
) -> Vec<(String, String)> {
    let timestamp = now_unix_s().to_string();
    let nonce = generate_nonce();
    let path_and_query = url_path_and_query(url);
    let canonical =
        canonical_request_with_hash(method, &path_and_query, &timestamp, &nonce, body_sha256_hex);
    let sig = hex_encode(&hmac_sha256(key.as_bytes(), canonical.as_bytes()));
    vec![
        (HEADER_TIMESTAMP.to_string(), timestamp),
        (HEADER_NONCE.to_string(), nonce),
        (
            HEADER_SIGNATURE.to_string(),
            format!("{SIGNATURE_PREFIX}{sig}"),
        ),
    ]
}

/// Build the three signature headers for an outgoing coordinator request,
/// signed with `key` (the first non-empty signing key). Never logs the key or
/// the signature value.
pub fn signed_request_headers(
    method: &str,
    url: &str,
    body: &[u8],
    key: &str,
) -> Vec<(String, String)> {
    signed_request_headers_with_hash(method, url, &sha256_hex(body), key)
}

/// Full header set for a coordinator request using a precomputed body SHA-256.
pub fn coordinator_headers_with_hash(
    token_env: &str,
    signing_key_env: Option<&str>,
    method: &str,
    url: &str,
    body_sha256_hex: &str,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let tokens = parse_tokens(&crate::node_auth::resolve_node_env(token_env));
    if let Some(first) = tokens.first() {
        out.push(("Authorization".to_string(), format!("Bearer {first}")));
    }
    let key_env = signing_key_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(token_env);
    let keys = parse_tokens(&crate::node_auth::resolve_node_env(key_env));
    if let Some(first) = keys.first() {
        out.extend(signed_request_headers_with_hash(
            method,
            url,
            body_sha256_hex,
            first,
        ));
    }
    out
}

/// Full header set for a coordinator request to a node: the bearer header
/// (first token of `token_env`) plus signature headers signed with the first
/// key of `signing_key_env`, falling back to `token_env` when unset. When no
/// key is available (open loopback setups) only the bearer header is sent.
pub fn coordinator_headers(
    token_env: &str,
    signing_key_env: Option<&str>,
    method: &str,
    url: &str,
    body: &[u8],
) -> Vec<(String, String)> {
    coordinator_headers_with_hash(token_env, signing_key_env, method, url, &sha256_hex(body))
}

// Replay protection.

/// Bounded replay cache of seen (nonce, timestamp) pairs. Entries whose
/// timestamp falls outside the skew window are pruned on every check; when
/// the cache is full the oldest entry is evicted. VecDeque keeps insertion
/// order so eviction is O(1).
#[derive(Default)]
pub struct ReplayCache {
    entries: VecDeque<(String, i64)>,
}

impl ReplayCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check-and-record: Ok(()) when the nonce is fresh, Err("replayed nonce")
    /// when it was seen within the skew window. `ts` is the request timestamp
    /// from the signature header; `now` is the current time in seconds.
    pub fn check_and_record(
        &mut self,
        nonce: &str,
        ts: i64,
        now: i64,
        max_skew_s: i64,
    ) -> Result<(), &'static str> {
        self.entries.retain(|(_, t)| (now - t).abs() <= max_skew_s);
        if self.entries.iter().any(|(n, _)| n == nonce) {
            return Err("replayed nonce");
        }
        if self.entries.len() >= MAX_REPLAY_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((nonce.to_string(), ts));
        Ok(())
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// True when ANY of the three signature headers is present. Used by workers to
/// decide whether a request carries (partial) signature material.
pub fn has_any_signature_header(headers: &HeaderMap) -> bool {
    headers.contains_key(HEADER_TIMESTAMP)
        || headers.contains_key(HEADER_NONCE)
        || headers.contains_key(HEADER_SIGNATURE)
}

/// Verify an incoming coordinator request signature using a precomputed body
/// SHA-256 hex digest (used for streaming binary endpoints like `/models/stage`).
#[allow(clippy::too_many_arguments)]
pub fn verify_request_signature_with_hash(
    method: &str,
    path_and_query: &str,
    body_sha256_hex: &str,
    headers: &HeaderMap,
    keys: &[String],
    max_skew_s: i64,
    now: i64,
    cache: &mut ReplayCache,
) -> Result<(), &'static str> {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let timestamp = get(HEADER_TIMESTAMP).ok_or("missing signature headers")?;
    let nonce = get(HEADER_NONCE).ok_or("missing signature headers")?;
    let signature = get(HEADER_SIGNATURE).ok_or("missing signature headers")?;
    if nonce.is_empty() || nonce.len() > 128 {
        return Err("invalid nonce");
    }
    let ts: i64 = timestamp.parse().map_err(|_| "stale or future timestamp")?;
    if (now - ts).abs() > max_skew_s {
        return Err("stale or future timestamp");
    }
    let Some(hex_part) = signature.strip_prefix(SIGNATURE_PREFIX) else {
        return Err("invalid signature");
    };
    let canonical =
        canonical_request_with_hash(method, path_and_query, timestamp, nonce, body_sha256_hex);
    let mut ok = false;
    for key in keys {
        let want = hex_encode(&hmac_sha256(key.as_bytes(), canonical.as_bytes()));
        ok |= constant_time_eq(hex_part.as_bytes(), want.as_bytes());
    }
    if !ok {
        return Err("invalid signature");
    }
    cache.check_and_record(nonce, ts, now, max_skew_s)
}

/// Verify an incoming coordinator request signature. `keys` holds the parsed
/// comma-separated signing keys (rotation: any key may have signed). Checks,
/// in order: all three headers present, nonce bounds, timestamp skew, HMAC
/// match against ANY key (constant time, no short-circuit), then records the
/// nonce in `cache`. Error strings never contain keys or signature values.
#[allow(clippy::too_many_arguments)]
pub fn verify_request_signature(
    method: &str,
    path_and_query: &str,
    body: &[u8],
    headers: &HeaderMap,
    keys: &[String],
    max_skew_s: i64,
    now: i64,
    cache: &mut ReplayCache,
) -> Result<(), &'static str> {
    verify_request_signature_with_hash(
        method,
        path_and_query,
        &sha256_hex(body),
        headers,
        keys,
        max_skew_s,
        now,
        cache,
    )
}

// Node URL transport validation (issue #5).

/// Validate a node URL's transport: https:// is always allowed; http:// only
/// on loopback hosts or when `allow_plaintext` is set; any other scheme is
/// rejected. Returns Err with a message naming the URL and reason.
pub fn validate_node_transport_url(url: &str, allow_plaintext: bool) -> Result<(), String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("node url '{url}' is missing a scheme"))?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if hostport.starts_with('[') {
        hostport
            .split_once(']')
            .map(|(h, _)| &h[1..])
            .unwrap_or(hostport)
    } else {
        hostport.split_once(':').map(|(h, _)| h).unwrap_or(hostport)
    };
    match scheme.as_str() {
        "https" | "lan" => Ok(()),
        "http" => {
            if is_loopback_host(host) || allow_plaintext {
                Ok(())
            } else {
                Err(format!(
                    "node url '{url}' uses plaintext http on non-loopback host '{host}'; \
set allow_plaintext=true to opt in or use an https or lan url"
                ))
            }
        }
        other => Err(format!(
            "node url '{url}' has unsupported scheme '{other}' (expected http, https, or lan)"
        )),
    }
}

/// Default for a worker's `--require-signed`: on when binding a non-loopback
/// host without --allow-insecure-lan, --allow-unsigned was not passed, and
/// signing keys are configured.
pub fn default_require_signed(
    host: &str,
    allow_insecure_lan: bool,
    allow_unsigned: bool,
    has_keys: bool,
) -> bool {
    !is_loopback_host(host) && !allow_insecure_lan && !allow_unsigned && has_keys
}

#[cfg(test)]
#[path = "node_transport_tests.rs"]
mod tests;
