// crates/locaility-cli/tests/common/fake_backend.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

#![allow(dead_code)]

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use bytes::Bytes;
use futures_util::Stream;
use serde_json::{json, Value};

use super::now_ms;

/// Mutable knobs for [`FakeBackend`].
pub struct FakeBackendState {
    pub delay_ms: AtomicU64,
    pub first_token_delay_ms: AtomicU64,
    pub status_override: AtomicU16,
    pub prompt_tokens: AtomicU64,
    pub completion_tokens: AtomicU64,
    pub reply_text: Mutex<String>,
    /// Optional scripted non-stream JSON responses (FIFO queue, popped once per request).
    pub scripted_responses: Mutex<VecDeque<(u16, Value)>>,
    /// Optional scripted SSE frame lists (FIFO queue; each inner Vec is raw SSE lines).
    pub scripted_streams: Mutex<VecDeque<Vec<String>>>,
    /// Counts streams whose receiver closed before completion (proving upstream abort).
    pub aborted_streams: AtomicU64,
    /// Counts streams that finished sending every frame.
    pub completed_streams: AtomicU64,
}

impl FakeBackendState {
    fn new() -> Self {
        Self {
            delay_ms: AtomicU64::new(0),
            first_token_delay_ms: AtomicU64::new(0),
            status_override: AtomicU16::new(200),
            prompt_tokens: AtomicU64::new(7),
            completion_tokens: AtomicU64::new(3),
            reply_text: Mutex::new(String::new()),
            scripted_responses: Mutex::new(VecDeque::new()),
            scripted_streams: Mutex::new(VecDeque::new()),
            aborted_streams: AtomicU64::new(0),
            completed_streams: AtomicU64::new(0),
        }
    }

    pub fn push_response(&self, status: u16, body: Value) {
        self.scripted_responses
            .lock()
            .unwrap()
            .push_back((status, body));
    }

    pub fn push_stream(&self, lines: Vec<String>) {
        self.scripted_streams.lock().unwrap().push_back(lines);
    }
}

#[derive(Clone)]
struct RecordedCall {
    model: String,
    content: String,
    at_ms: u64,
    body: Value,
}

#[derive(Clone)]
struct FakeState {
    seen: Arc<Mutex<Vec<Value>>>,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    state: Arc<FakeBackendState>,
}

/// In-process OpenAI-compatible fake backend on 127.0.0.1:0.
pub struct FakeBackend {
    pub url: String,
    pub seen: Arc<Mutex<Vec<Value>>>,
    pub state: Arc<FakeBackendState>,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    shutdown_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl FakeBackend {
    pub async fn start() -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(FakeBackendState::new());

        let app = axum::Router::new()
            .route("/health", get(fake_health))
            .route("/v1/models", get(fake_models))
            .route("/v1/chat/completions", post(fake_chat))
            .route("/v1/embeddings", post(fake_embeddings))
            .with_state(FakeState {
                seen: Arc::clone(&seen),
                calls: Arc::clone(&calls),
                state: Arc::clone(&state),
            });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake backend");
        let port = listener.local_addr().expect("local addr").port();

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });

        Self {
            url: format!("http://127.0.0.1:{port}"),
            seen,
            state,
            calls,
            shutdown_tx: Mutex::new(Some(tx)),
            handle: Mutex::new(Some(handle)),
        }
    }

    pub fn clear_calls(&self) {
        self.seen.lock().unwrap().clear();
        self.calls.lock().unwrap().clear();
    }

    pub fn snapshot_bodies(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }

    pub fn snapshot_calls(&self) -> Vec<(u64, String, String)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| (c.at_ms, c.model.clone(), c.content.clone()))
            .collect()
    }

    pub fn call_contents(&self, model: &str) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.model == model)
            .map(|c| c.content.clone())
            .collect()
    }
}

impl Drop for FakeBackend {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.lock().unwrap().take() {
            h.abort();
        }
    }
}

async fn fake_health() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"status":"ok"}"#,
    )
}

async fn fake_models() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"object":"list","data":[{"id":"fake"}]}"#,
    )
}

async fn fake_embeddings(Json(body): Json<Value>) -> impl IntoResponse {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("fake");
    (
        StatusCode::OK,
        Json(json!({
            "object": "list",
            "model": model,
            "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3]}],
            "usage": {"prompt_tokens": 2, "total_tokens": 2},
        })),
    )
}

fn last_user_content(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    for msg in messages.iter().rev() {
        if msg.get("role").and_then(Value::as_str) == Some("user") {
            return Some(match msg.get("content")? {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        }
    }
    None
}

fn directive_ms(content: &str, prefix: &str) -> u64 {
    for token in content.split_whitespace() {
        if let Some(rest) = token.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(v) = digits.parse::<u64>() {
                return v;
            }
        }
    }
    0
}

fn sse_chunk(model: &str, delta: Value, finish_reason: Value, usage: Value) -> Bytes {
    let mut chunk = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }],
    });
    if !usage.is_null() {
        chunk["usage"] = usage;
    }
    Bytes::from(format!("data: {chunk}\n\n"))
}

struct ChannelStream(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

async fn fake_chat(State(st): State<FakeState>, Json(body): Json<Value>) -> Response {
    let status_override = st.state.status_override.load(Ordering::SeqCst);
    if status_override != 200 {
        let code =
            StatusCode::from_u16(status_override).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return (
            code,
            Json(json!({
                "error": {
                    "message": "forced failure from fake backend",
                    "type": "server_error",
                    "code": "backend_error"
                }
            })),
        )
            .into_response();
    }

    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("fake")
        .to_string();
    let content = last_user_content(&body).unwrap_or_default();
    st.seen.lock().unwrap().push(body.clone());
    st.calls.lock().unwrap().push(RecordedCall {
        model: model.clone(),
        content: content.clone(),
        at_ms: now_ms(),
        body: body.clone(),
    });

    let sleep_ms = directive_ms(&content, "sleep:");
    let bodygap_ms = directive_ms(&content, "bodygap:");
    let chunkgap_ms = directive_ms(&content, "chunkgap:");
    let delay_ms = st.state.delay_ms.load(Ordering::SeqCst);
    let pre_sleep = sleep_ms.max(delay_ms);
    if pre_sleep > 0 {
        tokio::time::sleep(Duration::from_millis(pre_sleep)).await;
    }

    let prompt_tokens = st.state.prompt_tokens.load(Ordering::SeqCst);
    let completion_tokens = st.state.completion_tokens.load(Ordering::SeqCst);
    let usage = json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens,
    });

    if body.get("stream").and_then(Value::as_bool) == Some(true) {
        let scripted = st.state.scripted_streams.lock().unwrap().pop_front();
        let first_delay = st.state.first_token_delay_ms.load(Ordering::SeqCst);
        let full_reply = format!("echo: {content}");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let state_ref = Arc::clone(&st.state);
        tokio::spawn(async move {
            if first_delay > 0 {
                tokio::time::sleep(Duration::from_millis(first_delay)).await;
            }
            if let Some(lines) = scripted {
                for line in lines {
                    let frame = if line.ends_with("\n\n") {
                        line
                    } else {
                        format!("{line}\n\n")
                    };
                    if tx.send(Ok(Bytes::from(frame))).await.is_err() {
                        state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    if chunkgap_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(chunkgap_ms)).await;
                    }
                }
                state_ref.completed_streams.fetch_add(1, Ordering::SeqCst);
                return;
            }
            if chunkgap_ms > 0 {
                let bytes = full_reply.as_bytes();
                let step = (bytes.len() / 4).max(1);
                for (idx, chunk) in bytes.chunks(step).enumerate() {
                    let piece = String::from_utf8_lossy(chunk).into_owned();
                    let delta = if idx == 0 {
                        json!({"role": "assistant", "content": piece})
                    } else {
                        json!({"content": piece})
                    };
                    if tx
                        .send(Ok(sse_chunk(&model, delta, Value::Null, Value::Null)))
                        .await
                        .is_err()
                    {
                        state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(chunkgap_ms)).await;
                }
            } else {
                if tx
                    .send(Ok(sse_chunk(
                        &model,
                        json!({"role": "assistant", "content": "hi "}),
                        Value::Null,
                        Value::Null,
                    )))
                    .await
                    .is_err()
                {
                    state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                if bodygap_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(bodygap_ms)).await;
                }
                if tx
                    .send(Ok(sse_chunk(
                        &model,
                        json!({"content": "there"}),
                        Value::Null,
                        Value::Null,
                    )))
                    .await
                    .is_err()
                {
                    state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                    return;
                }
            }
            if tx
                .send(Ok(sse_chunk(&model, json!({}), json!("stop"), usage)))
                .await
                .is_err()
            {
                state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                return;
            }
            if tx
                .send(Ok(Bytes::from_static(b"data: [DONE]\n\n")))
                .await
                .is_err()
            {
                state_ref.aborted_streams.fetch_add(1, Ordering::SeqCst);
                return;
            }
            state_ref.completed_streams.fetch_add(1, Ordering::SeqCst);
        });
        return (
            [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
            axum::body::Body::from_stream(ChannelStream(rx)),
        )
            .into_response();
    }

    if bodygap_ms > 0 {
        tokio::time::sleep(Duration::from_millis(bodygap_ms)).await;
    }

    if let Some((code, payload)) = st.state.scripted_responses.lock().unwrap().pop_front() {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
        return (status, Json(payload)).into_response();
    }

    let override_text = st.state.reply_text.lock().unwrap().clone();
    let reply = if override_text.is_empty() {
        format!("echo: {content}")
    } else {
        override_text
    };
    let mut message = json!({"role": "assistant", "content": reply});
    if body.get("tools").and_then(Value::as_array).is_some() {
        message["tool_calls"] = json!([{
            "id": "call-1",
            "type": "function",
            "function": {"name": "get_weather", "arguments": "{}"}
        }]);
    }
    (
        StatusCode::OK,
        Json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": "stop"
            }],
            "usage": usage,
        })),
    )
        .into_response()
}
