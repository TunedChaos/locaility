// gateway/tests/common/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared helpers for black-box integration tests: in-process fake OpenAI
//! backend, raw HTTP/1.1 and RFC 6455 WebSocket clients, and gateway/node
//! subprocess harnesses.

#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use bytes::Bytes;
use futures_util::Stream;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Mutable knobs for [`FakeBackend`].
pub struct FakeBackendState {
    pub delay_ms: AtomicU64,
    pub first_token_delay_ms: AtomicU64,
    pub status_override: AtomicU16,
    pub prompt_tokens: AtomicU64,
    pub completion_tokens: AtomicU64,
    pub reply_text: Mutex<String>,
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
        }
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
        let first_delay = st.state.first_token_delay_ms.load(Ordering::SeqCst);
        let full_reply = format!("echo: {content}");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
        tokio::spawn(async move {
            if first_delay > 0 {
                tokio::time::sleep(Duration::from_millis(first_delay)).await;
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
                    let _ = tx
                        .send(Ok(sse_chunk(&model, delta, Value::Null, Value::Null)))
                        .await;
                    tokio::time::sleep(Duration::from_millis(chunkgap_ms)).await;
                }
            } else {
                let _ = tx
                    .send(Ok(sse_chunk(
                        &model,
                        json!({"role": "assistant", "content": "hi "}),
                        Value::Null,
                        Value::Null,
                    )))
                    .await;
                if bodygap_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(bodygap_ms)).await;
                }
                let _ = tx
                    .send(Ok(sse_chunk(
                        &model,
                        json!({"content": "there"}),
                        Value::Null,
                        Value::Null,
                    )))
                    .await;
            }
            let _ = tx
                .send(Ok(sse_chunk(&model, json!({}), json!("stop"), usage)))
                .await;
            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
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

/// Decoded HTTP/1.1 response.
#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// Send raw HTTP/1.1 bytes over loopback TCP and parse the response.
pub async fn raw_http(port: u16, raw: &[u8]) -> HttpResponse {
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect to server");
    stream.write_all(raw).await.expect("write raw request");
    stream.flush().await.expect("flush raw request");
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut expected_total: Option<usize> = None;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&tmp[..n]);
                if expected_total.is_none() {
                    if let Some(split) = find_subslice(&buf, b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..split]);
                        for line in head.split("\r\n").skip(1) {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    if let Ok(len) = v.trim().parse::<usize>() {
                                        expected_total = Some(split + 4 + len);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(total) = expected_total {
                    if buf.len() >= total {
                        break;
                    }
                }
            }
            Ok(Err(_)) => break,
        }
    }
    parse_response(&buf)
}

/// Send an HTTP/1.1 request without implicitly mutating Content-Type.
pub async fn http_req(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> HttpResponse {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("connection"))
    {
        req.push_str("Connection: close\r\n");
    }
    if !body.is_empty()
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut raw = req.into_bytes();
    raw.extend_from_slice(body);
    raw_http(port, &raw).await
}

/// Send a JSON POST request with Content-Type: application/json.
pub async fn post_json(
    port: u16,
    path: &str,
    body: &Value,
    extra_headers: &[(&str, &str)],
) -> HttpResponse {
    let mut hdrs = Vec::with_capacity(extra_headers.len() + 1);
    if !extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        hdrs.push(("Content-Type", "application/json"));
    }
    hdrs.extend_from_slice(extra_headers);
    let payload = serde_json::to_vec(body).expect("serialize json body");
    http_req(port, "POST", path, &hdrs, &payload).await
}

/// Send a GET request.
pub async fn get_req(port: u16, path: &str, headers: &[(&str, &str)]) -> HttpResponse {
    http_req(port, "GET", path, headers, &[]).await
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_response(buf: &[u8]) -> HttpResponse {
    let Some(split) = find_subslice(buf, b"\r\n\r\n") else {
        return HttpResponse {
            status: 599,
            headers: Vec::new(),
            body: buf.to_vec(),
        };
    };
    let head = String::from_utf8_lossy(&buf[..split]);
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|s| s.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(599);
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let raw_body = &buf[split + 4..];
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let body = if chunked {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = find_subslice(data, b"\r\n") {
        let size_str = String::from_utf8_lossy(&data[..pos]);
        let size =
            usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

/// Minimal RFC 6455 client over loopback TCP for WebSocket integration tests.
pub struct WsClient {
    stream: TcpStream,
    leftover: Vec<u8>,
}

impl WsClient {
    pub async fn connect(
        port: u16,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<Self, HttpResponse> {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("ws connect");
        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.expect("ws write");
        stream.flush().await.expect("ws flush");

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let split = loop {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
                .await
                .expect("ws handshake timeout")
                .expect("ws handshake read");
            if n == 0 {
                return Err(parse_response(&buf));
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos;
            }
        };
        let resp = parse_response(&buf[..split + 4]);
        if resp.status != 101 {
            return Err(resp);
        }
        Ok(Self {
            stream,
            leftover: buf[split + 4..].to_vec(),
        })
    }

    async fn read_exact_buf(&mut self, n: usize, timeout: Duration) -> Option<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut tmp = [0u8; 4096];
        while self.leftover.len() < n {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let got = tokio::time::timeout(rem, self.stream.read(&mut tmp))
                .await
                .ok()?
                .ok()?;
            if got == 0 {
                return None;
            }
            self.leftover.extend_from_slice(&tmp[..got]);
        }
        Some(self.leftover.drain(..n).collect())
    }

    /// Receive the next text frame (skipping ping/pong control frames).
    pub async fn recv_text(&mut self, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let hdr = self.read_exact_buf(2, rem).await?;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = (hdr[1] & 0x7f) as usize;
            let payload_len = match len7 {
                0..=125 => len7,
                126 => {
                    let b = self
                        .read_exact_buf(2, deadline.saturating_duration_since(Instant::now()))
                        .await?;
                    u16::from_be_bytes([b[0], b[1]]) as usize
                }
                127 => {
                    let b = self
                        .read_exact_buf(8, deadline.saturating_duration_since(Instant::now()))
                        .await?;
                    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as usize
                }
                _ => return None,
            };
            let mask = if masked {
                self.read_exact_buf(4, deadline.saturating_duration_since(Instant::now()))
                    .await?
            } else {
                Vec::new()
            };
            let mut payload = self
                .read_exact_buf(
                    payload_len,
                    deadline.saturating_duration_since(Instant::now()),
                )
                .await?;
            if masked {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }
            match opcode {
                1 => return Some(String::from_utf8_lossy(&payload).into_owned()),
                8 => return None,
                9 => {
                    // Reply with masked Pong.
                    let _ = self.send_frame(0x8a, &payload).await;
                }
                _ => continue,
            }
        }
    }

    /// Send a masked text frame to the server.
    pub async fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.send_frame(0x81, text.as_bytes()).await
    }

    async fn send_frame(&mut self, first: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut frame = vec![first];
        let mask_key = [0x11u8, 0x22, 0x33, 0x44];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask_key);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask_key[i % 4]);
        }
        self.stream.write_all(&frame).await?;
        self.stream.flush().await
    }
}

/// Running `locaility-gateway` subprocess.
pub struct GatewayProc {
    pub port: u16,
    pub base_url: String,
    pub state_dir: PathBuf,
    pub config_path: PathBuf,
    child: Child,
    log_path: PathBuf,
    _tmp: TempDir,
}

impl GatewayProc {
    pub async fn start(tag: &str, mut config: Value, extra_env: &[(&str, &str)]) -> Self {
        let tmp = TempDir::new(tag);
        let state_dir = tmp.path.join("state");
        fs::create_dir_all(&state_dir).expect("create state dir");
        let config_path = tmp.path.join("config.json");
        let port = free_port();

        let gw = config
            .as_object_mut()
            .expect("config object")
            .entry("gateway")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("gateway object");
        gw.entry("host").or_insert_with(|| json!("127.0.0.1"));
        gw.insert("port".into(), json!(port));

        fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).expect("write config");

        let log_path = tmp.path.join("gateway.log");
        let out_file = fs::File::create(&log_path).expect("create log file");
        let err_file = out_file.try_clone().expect("clone log file");

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"));
        cmd.args(["--config"])
            .arg(&config_path)
            .args(["--state-dir"])
            .arg(&state_dir)
            .env("LOCAILITY_STATE", &state_dir)
            .env_remove("LOCAILITY_ADMIN_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file));
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().expect("spawn locaility-gateway");
        let mut proc = Self {
            port,
            base_url: format!("http://127.0.0.1:{port}"),
            state_dir,
            config_path,
            child,
            log_path,
            _tmp: tmp,
        };
        wait_port_healthy(proc.port, &mut proc.child, &proc.log_path).await;
        proc
    }

    pub fn write_config(&self, config: &Value) {
        fs::write(
            &self.config_path,
            serde_json::to_vec_pretty(config).unwrap(),
        )
        .expect("rewrite config");
    }
}

impl Drop for GatewayProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Running `locaility-gateway node` subprocess.
pub struct NodeProc {
    pub port: u16,
    pub base_url: String,
    pub state_dir: PathBuf,
    child: Child,
    log_path: PathBuf,
    _tmp: TempDir,
}

impl NodeProc {
    pub async fn start(
        tag: &str,
        config: Value,
        extra_env: &[(&str, &str)],
        extra_args: &[&str],
    ) -> Self {
        let tmp = TempDir::new(tag);
        let state_dir = tmp.path.join("state");
        fs::create_dir_all(&state_dir).expect("create node state dir");
        let config_path = tmp.path.join("config.json");
        let port = free_port();
        fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap())
            .expect("write node config");

        let log_path = tmp.path.join("node.log");
        let out_file = fs::File::create(&log_path).expect("create node log");
        let err_file = out_file.try_clone().expect("clone node log");

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"));
        cmd.args(["node", "--host", "127.0.0.1", "--port", &port.to_string()])
            .arg("--config")
            .arg(&config_path)
            .arg("--state-dir")
            .arg(&state_dir)
            .args(extra_args)
            .env("LOCAILITY_STATE", &state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file));
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().expect("spawn locaility-gateway node");
        let mut proc = Self {
            port,
            base_url: format!("http://127.0.0.1:{port}"),
            state_dir,
            child,
            log_path,
            _tmp: tmp,
        };
        wait_port_healthy(proc.port, &mut proc.child, &proc.log_path).await;
        proc
    }
}

impl Drop for NodeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_port_healthy(port: u16, child: &mut Child, log_path: &PathBuf) {
    let start = Instant::now();
    let mut last = String::from("no response");
    while start.elapsed() < Duration::from_secs(10) {
        if let Ok(Some(status)) = child.try_wait() {
            let log = fs::read_to_string(log_path).unwrap_or_default();
            panic!("process for 127.0.0.1:{port} exited early with {status}\nlog:\n{log}");
        }
        if let Ok(mut s) = TcpStream::connect(format!("127.0.0.1:{port}")).await {
            let req = format!(
                "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if s.write_all(req.as_bytes()).await.is_ok() {
                let mut buf = Vec::new();
                if s.read_to_end(&mut buf).await.is_ok() {
                    let resp = parse_response(&buf);
                    if resp.status == 200 || resp.status == 401 {
                        return;
                    }
                    last = format!("HTTP {}", resp.status);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = fs::read_to_string(log_path).unwrap_or_default();
    panic!("process on 127.0.0.1:{port} not healthy within 10s (last: {last})\nlog:\n{log}");
}
