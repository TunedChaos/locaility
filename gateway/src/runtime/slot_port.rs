// gateway/src/runtime/slot_port.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated per-slot backend port selection and non-`SO_REUSEADDR` bind probing
//! (with BSD/Darwin `sin_len`/`sin6_len` compatibility).

use super::engines::{is_llamacpp_family, RT_PIPER, RT_TOOL_VENV, RT_WHISPERCPP};

/// Compute the port offset from `backend_port` for an isolated slot server.
/// Offset `0` (`backend_port`) is reserved for the shared GPU router, and
/// offsets `1..total_slots` belong to `idx = 1..total_slots`, so an `idx == 0`
/// isolated slot binds `total_slots.max(1)` (staying inside contiguous worker
/// firewall blocks such as `18771..=18778`).
pub(crate) fn isolated_slot_port_offset(idx: usize, total_slots: usize) -> u16 {
    if idx == 0 {
        (total_slots.max(1)) as u16
    } else {
        idx as u16
    }
}

/// Check whether `(host, port)` can be bound WITHOUT `SO_REUSEADDR` so backends
/// using `cpp-httplib` default socket binds (`whisper-server`) never hit
/// `EADDRINUSE` against a recently vacated `TIME_WAIT` port.
#[cfg(unix)]
fn can_bind_without_reuseaddr(host: &str, port: u16) -> bool {
    use std::net::{SocketAddr, ToSocketAddrs};
    let bind_host = if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    };
    let Ok(mut addrs) = (bind_host, port).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    unsafe {
        match addr {
            SocketAddr::V4(v4) => {
                let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                if fd < 0 {
                    return false;
                }
                let mut sin: libc::sockaddr_in = std::mem::zeroed();
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                {
                    sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
                }
                sin.sin_family = libc::AF_INET as libc::sa_family_t;
                sin.sin_port = v4.port().to_be();
                sin.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
                let ok = libc::bind(
                    fd,
                    (&raw const sin).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                ) == 0;
                libc::close(fd);
                ok
            }
            SocketAddr::V6(v6) => {
                let fd = libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0);
                if fd < 0 {
                    return false;
                }
                let mut sin6: libc::sockaddr_in6 = std::mem::zeroed();
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                {
                    sin6.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
                }
                sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                sin6.sin6_port = v6.port().to_be();
                sin6.sin6_flowinfo = v6.flowinfo();
                sin6.sin6_addr.s6_addr = v6.ip().octets();
                sin6.sin6_scope_id = v6.scope_id();
                let ok = libc::bind(
                    fd,
                    (&raw const sin6).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                ) == 0;
                libc::close(fd);
                ok
            }
        }
    }
}

#[cfg(not(unix))]
fn can_bind_without_reuseaddr(host: &str, port: u16) -> bool {
    let bind_host = if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    };
    std::net::TcpListener::bind((bind_host, port)).is_ok()
}

/// Select a clean port inside the contiguous worker backend window
/// (`backend_port + 1..=backend_port + max(total_slots + 5, 7)`), preferring
/// `isolated_slot_port_offset(idx, total_slots)` and rotating past `TIME_WAIT`
/// or sibling-occupied ports without colliding with `backend_port` (`offset 0`).
pub(crate) fn pick_isolated_slot_port(
    host: &str,
    backend_port: u16,
    idx: usize,
    total_slots: usize,
    reserved_ports: &[u16],
) -> u16 {
    let preferred_off = isolated_slot_port_offset(idx, total_slots);
    let preferred = backend_port.saturating_add(preferred_off);
    if !reserved_ports.contains(&preferred) && can_bind_without_reuseaddr(host, preferred) {
        return preferred;
    }
    let max_slot_off = (total_slots.max(1)) as u16;
    let upper_off = max_slot_off.saturating_add(5).max(7);
    for off in (max_slot_off.saturating_add(1))..=upper_off {
        let cand = backend_port.saturating_add(off);
        if !reserved_ports.contains(&cand) && can_bind_without_reuseaddr(host, cand) {
            return cand;
        }
    }
    preferred
}

/// Canonical readiness probe path for an isolated per-slot runtime server.
pub(crate) fn isolated_runtime_health_path(eff_rt: &str) -> &'static str {
    if is_llamacpp_family(eff_rt) {
        "/models"
    } else if matches!(eff_rt, RT_WHISPERCPP | RT_PIPER | RT_TOOL_VENV) {
        "/health"
    } else {
        "/v1/models"
    }
}
