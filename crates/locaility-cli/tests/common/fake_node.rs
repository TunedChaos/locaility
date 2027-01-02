// crates/locaility-cli/tests/common/fake_node.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! In-process worker control plane backed by a [`FakeBackend`] plus shared
//! chat/preload/wait helpers for multi-slot load-balancing and pool tests.

#![allow(dead_code)]

use std::time::{Duration, Instant};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{get_req, post_json, HttpResponse};

pub struct FakeNode {
    pub base_url: String,
    tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl FakeNode {
    pub async fn start(backend_url: String, load_delay_ms: u64) -> Self {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"ok": true})) }))
            .route("/unload", post(|| async { Json(json!({"ok": true})) }))
            .route(
                "/load",
                post(move |Json(b): Json<Value>| {
                    let u = backend_url.clone();
                    async move {
                        if load_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(load_delay_ms)).await;
                        }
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

    pub async fn stop(mut self) {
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

pub async fn chat_req(
    port: u16,
    model: &str,
    content: &str,
    headers: &[(&str, &str)],
) -> HttpResponse {
    post_json(
        port,
        "/v1/chat/completions",
        &json!({"model": model, "messages": [{"role": "user", "content": content}]}),
        headers,
    )
    .await
}

pub async fn preload_slot(port: u16, model: &str, slot: &str) {
    let resp = post_json(
        port,
        "/admin/load",
        &json!({"model": model, "slot": slot}),
        &[],
    )
    .await;
    assert_eq!(
        resp.status,
        200,
        "preload {model} into {slot} failed: {}",
        resp.text()
    );
}

pub async fn wait_running(port: u16, want: i64, limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let h = get_req(port, "/health", &[]).await.json();
        if h["running"].as_i64() == Some(want) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}
