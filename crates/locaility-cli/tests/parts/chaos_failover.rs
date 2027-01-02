// crates/locaility-cli/tests/parts/chaos_failover.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node worker failover storm chaos integration test for `chaos_soak`.

use std::time::{Duration, Instant};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{chat_req, wait_health_eq};
use crate::common::{get_req, post_json, FakeBackend, GatewayProc};

async fn wait_node_state(port: u16, checks: &[(&str, &str)], limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let nodes = get_req(port, "/admin/nodes", &[]).await.json();
        let arr = nodes["nodes"].as_array().cloned().unwrap_or_default();
        if checks
            .iter()
            .all(|(name, st)| arr.iter().any(|n| n["name"] == *name && n["state"] == *st))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Minimal in-process worker control plane backed by a [`FakeBackend`] so the
/// real gateway binary exercises its HTTP node client, health probes, and failover.
struct FakeNode {
    base_url: String,
    tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl FakeNode {
    async fn start(backend_url: String) -> Self {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"ok": true})) }))
            .route("/unload", post(|| async { Json(json!({"ok": true})) }))
            .route(
                "/load",
                post(move |Json(b): Json<Value>| {
                    let u = backend_url.clone();
                    async move {
                        let m = b["model"].as_str().unwrap_or("alpha");
                        let s = b["slot"].as_str().unwrap_or("slot1");
                        Json(json!({"url": u, "api_model": m, "model": m, "slot": s}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            h.abort();
            let _ = h.await;
        }
    }
}

impl Drop for FakeNode {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

#[tokio::test]
async fn worker_failover_storm_routes_to_healthy_sibling() {
    let fake_a = FakeBackend::start().await;
    let fake_b = FakeBackend::start().await;
    let worker_a = FakeNode::start(fake_a.url.clone()).await;
    let worker_b = FakeNode::start(fake_b.url.clone()).await;

    let gw = GatewayProc::start(
        "chaos-failover",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 32,
                "node_health_interval_s": 0.4,
                "node_health_timeout_s": 0.5,
                "node_failure_threshold": 2,
            },
            "nodes": {
                "worker-a": { "url": worker_a.base_url, "allow_plaintext": true, "priority": 10, "weight": 1.0 },
                "worker-b": { "url": worker_b.base_url, "allow_plaintext": true, "priority": 0, "weight": 1.0 },
            },
            "slots": [
                { "name": "slot-a", "node": "worker-a", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 },
                { "name": "slot-b", "node": "worker-b", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 },
            ],
            "models": { "alpha": {"memory_gib": 8, "max_replicas": 1} }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    let load = post_json(
        port,
        "/admin/load",
        &json!({"model": "alpha", "slot": "slot-a"}),
        &[],
    )
    .await;
    assert_eq!(load.status, 200, "load slot-a failed: {}", load.text());
    let warmup = chat_req(port, "alpha", "warmup-on-a", &[]).await;
    assert_eq!(warmup.status, 200, "warmup failed: {}", warmup.text());
    assert_eq!(warmup.header("x-locaility-slot"), Some("slot-a"));

    worker_a.stop().await;
    drop(fake_a);
    tokio::time::sleep(Duration::from_millis(25)).await;

    let handles: Vec<_> = (0..8)
        .map(|i| {
            tokio::spawn(async move { chat_req(port, "alpha", &format!("storm-{i}"), &[]).await })
        })
        .collect();
    let mut failover_headers = 0usize;
    for h in handles {
        let resp = tokio::time::timeout(Duration::from_secs(15), h)
            .await
            .expect("failover storm timed out")
            .expect("storm join");
        assert_eq!(resp.status, 200, "failover request failed: {}", resp.text());
        assert_eq!(resp.header("x-locaility-slot"), Some("slot-b"));
        if resp.header("x-locaility-failover") == Some("slot-a->slot-b") {
            failover_headers += 1;
        }
    }
    assert!(
        failover_headers >= 1,
        "expected X-LOCAILITY-Failover: slot-a->slot-b"
    );
    assert_eq!(
        fake_b.snapshot_calls().len(),
        8,
        "all 8 storm requests must hit worker-b"
    );

    assert!(
        wait_node_state(
            port,
            &[("worker-a", "down"), ("worker-b", "healthy")],
            Duration::from_secs(6)
        )
        .await,
        "expected worker-a down and worker-b healthy: {}",
        get_req(port, "/admin/nodes", &[]).await.text()
    );
    assert!(wait_health_eq(port, Some(0), Some(0), Duration::from_secs(5)).await);

    worker_b.stop().await;
    drop(fake_b);
    assert!(wait_node_state(port, &[("worker-b", "down")], Duration::from_secs(6)).await);
    let all_down = chat_req(port, "alpha", "all-workers-down", &[]).await;
    assert_eq!(
        all_down.status,
        503,
        "expected 503 node_unavailable, got {}",
        all_down.text()
    );
    assert_eq!(all_down.json()["error"]["code"], "node_unavailable");
}
