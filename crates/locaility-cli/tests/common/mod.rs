// crates/locaility-cli/tests/common/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared helpers for black-box integration tests: in-process fake OpenAI
//! backend, raw HTTP/1.1 and RFC 6455 WebSocket clients, and gateway/node
//! subprocess harnesses.

#![allow(dead_code, unused_imports)]

mod fake_backend;
mod fake_node;
mod http;
mod procs;
mod ws;

pub use fake_backend::{FakeBackend, FakeBackendState};
pub use fake_node::{chat_req, preload_slot, wait_running, FakeNode};
pub use http::{get_req, http_req, post_json, raw_http, HttpResponse};
pub use procs::{GatewayProc, NodeProc};
pub use ws::WsClient;

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unique temp directory removed on drop.
pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("locaility-it-{tag}-{}-{n}", std::process::id(),));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Bind a unique ephemeral loopback port for this test process.
///
/// Tracks previously handed-out ports so concurrent tests in the same binary
/// cannot receive the same port after the probe listener drops (Windows reuses
/// freshly closed unbound ephemeral ports aggressively).
pub fn free_port() -> u16 {
    static ALLOCATED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    let used = ALLOCATED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = used.lock().unwrap_or_else(|e| e.into_inner());
    let mut held = Vec::new();
    for _ in 0..256 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        if guard.insert(port) {
            return port;
        }
        held.push(listener);
    }
    panic!("could not allocate a unique ephemeral port after 256 attempts");
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
