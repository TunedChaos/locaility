// gateway/src/node/rpc_tunnel/protocol.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wire framing, subkey derivation, LAN-only IP guard, coordinator allowlist,
//! and URL transport validation for `locaility-rpc-v1`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::chacha20poly1305::{open, seal, COUNTER_96_LEN, KEY_LEN, TAG_LEN};
use crate::node_transport::{hmac_sha256, validate_node_transport_url};

pub const UPGRADE_PROTOCOL: &str = "locaility-rpc-v1";
pub const HEADER_COORDINATOR_ID: &str = "x-locaility-coordinator-id";
pub const HEADER_SERVER_NONCE: &str = "x-locaility-server-nonce";

pub const MAX_FRAME_PAYLOAD: usize = 65_536;
pub const HEADER_LEN: usize = 13;
pub const FRAME_OVERHEAD: usize = HEADER_LEN + TAG_LEN;

pub const FRAME_KIND_DATA: u8 = 0x01;
pub const FRAME_KIND_PING: u8 = 0x02;
pub const FRAME_KIND_PONG: u8 = 0x03;
pub const FRAME_KIND_CLOSE_ERROR: u8 = 0x04;

pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
pub const DEFAULT_DEAD_PEER_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelKeys {
    pub c2s_key: [u8; KEY_LEN],
    pub s2c_key: [u8; KEY_LEN],
    pub c2s_iv_prefix: [u8; 4],
    pub s2c_iv_prefix: [u8; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelFrame {
    pub kind: u8,
    pub payload: Vec<u8>,
}

/// Derive directional 256-bit ChaCha20-Poly1305 keys and 32-bit nonce prefixes
/// from the shared HMAC signing key, session ID, connection counter, and nonces.
pub fn derive_tunnel_keys(
    signing_key: &[u8],
    session_id: &str,
    conn_id: u64,
    client_nonce: &str,
    server_nonce: &str,
) -> TunnelKeys {
    let c2s_ctx =
        format!("locaility-rpc-v1:c2s:{session_id}:{conn_id}:{client_nonce}:{server_nonce}");
    let s2c_ctx =
        format!("locaility-rpc-v1:s2c:{session_id}:{conn_id}:{client_nonce}:{server_nonce}");
    let iv_ctx =
        format!("locaility-rpc-v1:iv:{session_id}:{conn_id}:{client_nonce}:{server_nonce}");
    let c2s_key = hmac_sha256(signing_key, c2s_ctx.as_bytes());
    let s2c_key = hmac_sha256(signing_key, s2c_ctx.as_bytes());
    let iv_material = hmac_sha256(signing_key, iv_ctx.as_bytes());
    let c2s_iv_prefix: [u8; 4] = iv_material[0..4].try_into().expect("4-byte c2s prefix");
    let s2c_iv_prefix: [u8; 4] = iv_material[4..8].try_into().expect("4-byte s2c prefix");
    TunnelKeys {
        c2s_key,
        s2c_key,
        c2s_iv_prefix,
        s2c_iv_prefix,
    }
}

/// Unwrap IPv4-mapped IPv6 (`::ffff:a.b.c.d`) into canonical `IpAddr::V4` so
/// dual-stack listeners never misclassify public IPv4 peers or miss LAN CIDRs.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

fn is_cgnat_v4(v4: Ipv4Addr) -> bool {
    let oct = v4.octets();
    oct[0] == 100 && (oct[1] & 0b1100_0000) == 64
}

fn is_ula_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_link_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

/// True only for loopback, RFC 1918 private LAN, RFC 6598 CGNAT / Tailscale
/// (`100.64.0.0/10`), link-local, and RFC 4193 IPv6 ULA (`fc00::/7`) addresses.
pub fn is_lan_or_private_overlay_ip(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_cgnat_v4(v4)
        }
        IpAddr::V6(v6) => v6.is_loopback() || is_ula_v6(v6) || is_link_local_v6(v6),
    }
}

fn ip_matches_cidr(peer: IpAddr, cidr: &str) -> bool {
    let Some((addr_str, prefix_str)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(net_ip) = addr_str.trim().parse::<IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix_str.trim().parse::<u32>() else {
        return false;
    };
    match (canonical_ip(peer), canonical_ip(net_ip)) {
        (IpAddr::V4(p), IpAddr::V4(n)) if prefix <= 32 => {
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - prefix);
            (u32::from(p) & mask) == (u32::from(n) & mask)
        }
        (IpAddr::V6(p), IpAddr::V6(n)) if prefix <= 128 => {
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - prefix);
            (u128::from(p) & mask) == (u128::from(n) & mask)
        }
        _ => false,
    }
}

/// Fail-closed coordinator allowlist check:
/// - Rejects when `allowlist` is empty.
/// - Rejects any public non-LAN `peer_ip`, even if `coordinator_id` matches.
/// - Passes when an allowlist entry matches `peer_ip` (exact IP or CIDR) OR
///   matches the signed `coordinator_id` (case-insensitive).
pub fn coordinator_allowed(
    allowlist: &[String],
    coordinator_id: Option<&str>,
    peer_ip: IpAddr,
) -> bool {
    let peer = canonical_ip(peer_ip);
    if allowlist.is_empty() || !is_lan_or_private_overlay_ip(peer) {
        return false;
    }
    let cid = coordinator_id.map(str::trim).filter(|s| !s.is_empty());
    for raw in allowlist {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.contains('/') {
            if ip_matches_cidr(peer, entry) {
                return true;
            }
            continue;
        }
        if let Ok(allow_ip) = entry.parse::<IpAddr>() {
            if canonical_ip(allow_ip) == peer {
                return true;
            }
            continue;
        }
        if let Some(id) = cid {
            if id.eq_ignore_ascii_case(entry) {
                return true;
            }
        }
    }
    false
}

/// Validate a shard worker URL for the HTTP/1.1 Upgrade RPC tunnel:
/// fails fast on `https://` reverse proxies (since `locaility-rpc-v1` upgrades
/// raw HTTP/1.1 sockets and encrypts frames in-band with ChaCha20-Poly1305),
/// and enforces `allow_plaintext` on off-loopback `http://`.
//TODO(mode-b-m2): wired into coordinator sharding::orchestrator in Milestone 2.
#[cfg_attr(not(test), allow(dead_code))]
pub fn validate_rpc_tunnel_node_url(url: &str, allow_plaintext: bool) -> Result<(), String> {
    if url.trim().to_ascii_lowercase().starts_with("https://") {
        return Err(format!(
            "shard node url '{url}' uses https:// reverse-proxying; Mode B RPC tunnels upgrade \
             direct LAN/WireGuard/Tailscale http:// connections (with allow_plaintext=true) and \
             encrypt all frames in-band with ChaCha20-Poly1305 AEAD"
        ));
    }
    validate_node_transport_url(url, allow_plaintext)
}

#[inline]
fn frame_counter_96(dir_prefix: &[u8; 4], seq: u64) -> [u8; COUNTER_96_LEN] {
    let sb = seq.to_be_bytes();
    [
        dir_prefix[0],
        dir_prefix[1],
        dir_prefix[2],
        dir_prefix[3],
        sb[0],
        sb[1],
        sb[2],
        sb[3],
        sb[4],
        sb[5],
        sb[6],
        sb[7],
    ]
}

#[inline]
fn valid_kind(kind: u8) -> bool {
    matches!(
        kind,
        FRAME_KIND_DATA | FRAME_KIND_PING | FRAME_KIND_PONG | FRAME_KIND_CLOSE_ERROR
    )
}

pub async fn write_sealed_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    key: &[u8; KEY_LEN],
    iv_prefix: &[u8; 4],
    seq: &mut u64,
    kind: u8,
    payload: &[u8],
) -> Result<(), String> {
    if !valid_kind(kind) {
        return Err(format!("invalid tunnel frame kind 0x{kind:02x}"));
    }
    if payload.len() > MAX_FRAME_PAYLOAD {
        return Err(format!(
            "tunnel frame payload {} exceeds max {}",
            payload.len(),
            MAX_FRAME_PAYLOAD
        ));
    }
    let cur_seq = *seq;
    let next_seq = cur_seq
        .checked_add(1)
        .ok_or_else(|| "tunnel frame sequence overflow".to_string())?;
    let mut hdr = [0u8; HEADER_LEN];
    hdr[0] = kind;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    hdr[5..13].copy_from_slice(&cur_seq.to_be_bytes());
    let ctr96 = frame_counter_96(iv_prefix, cur_seq);
    let (ct, tag) = seal(key, &ctr96, &hdr, payload);

    let mut wire = Vec::with_capacity(FRAME_OVERHEAD + ct.len());
    wire.extend_from_slice(&hdr);
    wire.extend_from_slice(&ct);
    wire.extend_from_slice(&tag);
    writer
        .write_all(&wire)
        .await
        .map_err(|e| format!("tunnel frame write failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("tunnel frame flush failed: {e}"))?;
    *seq = next_seq;
    Ok(())
}

pub async fn read_opened_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    key: &[u8; KEY_LEN],
    iv_prefix: &[u8; 4],
    expected_seq: &mut u64,
) -> Result<Option<TunnelFrame>, String> {
    let mut first = [0u8; 1];
    match reader.read_exact(&mut first).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(format!("tunnel frame header read failed: {e}")),
    }
    let mut rest = [0u8; HEADER_LEN - 1];
    reader
        .read_exact(&mut rest)
        .await
        .map_err(|e| format!("truncated tunnel frame header: {e}"))?;
    let mut hdr = [0u8; HEADER_LEN];
    hdr[0] = first[0];
    hdr[1..].copy_from_slice(&rest);

    let kind = hdr[0];
    if !valid_kind(kind) {
        return Err(format!("unknown tunnel frame kind 0x{kind:02x}"));
    }
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_FRAME_PAYLOAD {
        return Err(format!(
            "tunnel frame length {len} exceeds max {MAX_FRAME_PAYLOAD}"
        ));
    }
    let wire_seq = u64::from_be_bytes([
        hdr[5], hdr[6], hdr[7], hdr[8], hdr[9], hdr[10], hdr[11], hdr[12],
    ]);
    if wire_seq != *expected_seq {
        return Err(format!(
            "out-of-order tunnel frame sequence (expected {}, got {wire_seq})",
            *expected_seq
        ));
    }
    let mut body_and_tag = vec![0u8; len + TAG_LEN];
    reader
        .read_exact(&mut body_and_tag)
        .await
        .map_err(|e| format!("truncated tunnel frame body: {e}"))?;
    let (ct, tag_slice) = body_and_tag.split_at(len);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(tag_slice);
    let ctr96 = frame_counter_96(iv_prefix, wire_seq);
    let payload = open(key, &ctr96, &hdr, ct, &tag)?;
    *expected_seq = expected_seq
        .checked_add(1)
        .ok_or_else(|| "tunnel frame sequence overflow".to_string())?;
    Ok(Some(TunnelFrame { kind, payload }))
}
