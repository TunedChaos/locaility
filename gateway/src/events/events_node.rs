// gateway/src/events/events_node.rs
//! Worker-node event surface (issue #34): GET /events (SSE), GET /events/ws
//! (WebSocket), and GET /events/wait on the locaility-node agent. The gateway
//! side lives in events_http.rs; the node reuses its query shapes, SSE frame
//! helpers, and wait loop. Auth is the node's own bearer token plus the
//! optional HMAC signature guard from node.rs, never the admin API auth.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::events::{EventBus, EventFilter};
use crate::events_http::{
    self, sse_frame, sse_live_stream, EventsQuery, WaitQuery, WAIT_DEFAULT_TYPES,
};
use crate::node::{signature_guard, unauthorized, NodeState};

/// Default and maximum /events/wait timeouts, in seconds (same as the
/// gateway-side wait API).
const WAIT_TIMEOUT_DEFAULT: f64 = 60.0;
const WAIT_TIMEOUT_MAX: f64 = 300.0;

/// Run the node's shared auth gates (bearer token, then optional signature)
/// for one event endpoint. Returns Some(response) when the request must be
/// rejected.
async fn guard(
    state: &NodeState,
    method: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    path: &str,
) -> Option<Response> {
    if let Some(resp) = unauthorized(state, headers, path) {
        return Some(resp);
    }
    signature_guard(state, method, uri, headers, &[], path).await
}

/// GET /events on a worker: replay from `since` (query or Last-Event-ID
/// header), then stream live events as SSE frames.
pub(crate) async fn node_events_sse(
    State(state): State<NodeState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
    uri: axum::http::Uri,
) -> Response {
    if let Some(resp) = guard(&state, "GET", &uri, &headers, "/events").await {
        return resp;
    }
    let filter = EventFilter::from_query(
        query.types.as_deref(),
        query.model,
        query.slot,
        query.node,
        query.task_id,
    );
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let since = query.since.or(last_event_id).unwrap_or(0);
    // Subscribe first, then read the ring: events emitted in between arrive on
    // the receiver AND may appear in the replay; min_seq dedupes the overlap.
    let rx = state.events.subscribe();
    let replayed: Vec<_> = state.events.replay_since(since, &filter);
    let min_seq = replayed.iter().map(|ev| ev.seq).max().unwrap_or(since);
    let mut body = String::new();
    for event in &replayed {
        body.push_str(&String::from_utf8_lossy(&sse_frame(event)));
    }
    let stream = futures_util::stream::once(async move { Ok(Bytes::from(body)) })
        .chain(sse_live_stream(rx, min_seq));
    match Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .header(axum::http::header::CONNECTION, "keep-alive")
        .body(axum::body::Body::from_stream(stream))
    {
        Ok(resp) => resp,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// GET /events/ws on a worker: upgrade when the bearer token passes, then
/// stream matching events as JSON text frames. Client filter updates
/// ({...} or {"subscribe": {...}}) narrow or widen the subscription.
pub(crate) async fn node_events_ws(
    State(state): State<NodeState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/events/ws") {
        return resp;
    }
    ws.on_upgrade(move |socket| node_ws_serve(socket, state.events))
        .into_response()
}

async fn node_ws_serve(mut socket: WebSocket, bus: Arc<EventBus>) {
    let mut filter = EventFilter::default();
    let mut rx = bus.subscribe();
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.tick().await;
    loop {
        tokio::select! {
            msg = socket.recv() => {
                match msg {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() { return; }
                    }
                    Some(Ok(Message::Text(t))) => {
                        // Filter update: a bare object or {"subscribe": {...}}.
                        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&t) else { continue };
                        let inner = obj
                            .get("subscribe")
                            .filter(|v| v.is_object())
                            .cloned()
                            .unwrap_or(Value::Object(obj));
                        let Ok(q) = serde_json::from_value::<EventsQuery>(inner) else { continue };
                        filter = EventFilter::from_query(
                            q.types.as_deref(), q.model, q.slot, q.node, q.task_id,
                        );
                    }
                    _ => {}
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(event) if filter.matches(&event) => {
                        if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() { return; }
            }
        }
    }
}

/// GET /events/wait on a worker: resolve from the replay ring when possible,
/// otherwise hold until a matching event arrives or the timeout (default 60s,
/// clamped to 300s) expires. The node has no scheduler, so there is no live
/// snapshot check; the ring and the live bus are the whole truth.
pub(crate) async fn node_events_wait(
    State(state): State<NodeState>,
    headers: HeaderMap,
    Query(query): Query<WaitQuery>,
    uri: axum::http::Uri,
) -> Response {
    if let Some(resp) = guard(&state, "GET", &uri, &headers, "/events/wait").await {
        return resp;
    }
    let timeout_s = query
        .timeout_s
        .unwrap_or(WAIT_TIMEOUT_DEFAULT)
        .clamp(0.0, WAIT_TIMEOUT_MAX);
    let filter = EventFilter::from_query(
        Some(query.types.as_deref().unwrap_or(WAIT_DEFAULT_TYPES)),
        query.model,
        query.slot,
        query.node,
        query.task_id,
    );
    // No explicit since: match anything already on the ring (latest seq would
    // match nothing); with one: replay forward from it. Subscribe before
    // reading the ring so nothing slips between the two.
    let rx = state.events.subscribe();
    let since = query.since.unwrap_or(0);
    let result =
        events_http::wait_replay_or_live(&state.events, rx, &filter, since, timeout_s).await;
    events_http::wait_response(&state.events, result)
}
