// gateway/src/events/events_http.rs
//! HTTP event surface (issue #34): SSE stream (/events), WebSocket stream
//! (/events/ws), and the one-shot wait API (/events/wait). Webhook CRUD and
//! the node event push live in events_admin.rs. Every endpoint uses the same
//! admin auth as the rest of the admin API, so worker node mode (no admin
//! token configured) keeps working unchanged.

use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::header::{CONNECTION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::error::unauthorized_response;
use crate::events::{self, snapshot_event, EventBus, EventFilter, GatewayEvent};
use crate::state::AppState;

/// Keepalive comment interval for the SSE stream and ping interval for the
/// WebSocket stream.
const KEEPALIVE: Duration = Duration::from_secs(30);
/// WebSocket token-message auth window (same as the dashboard socket).
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Default and maximum /events/wait timeouts, in seconds.
const WAIT_TIMEOUT_DEFAULT: f64 = 60.0;
const WAIT_TIMEOUT_MAX: f64 = 300.0;
/// Default wait types when the query omits them.
pub(crate) const WAIT_DEFAULT_TYPES: &str = "slot.open,slot.idle,queue.drained";

// ---------------------------------------------------------------------------
// Query and body shapes
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
pub struct EventsQuery {
    pub types: Option<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub node: Option<String>,
    pub task_id: Option<String>,
    pub since: Option<u64>,
}

#[derive(serde::Deserialize)]
pub struct WaitQuery {
    pub types: Option<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub node: Option<String>,
    pub task_id: Option<String>,
    pub since: Option<u64>,
    pub timeout_s: Option<f64>,
    pub immediate: Option<bool>,
}

// ---------------------------------------------------------------------------
// GET /events: Server-Sent Events stream
// ---------------------------------------------------------------------------

/// One SSE frame for an event: id, event type, and the JSON payload.
pub(crate) fn sse_frame(event: &GatewayEvent) -> Bytes {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    Bytes::from(format!(
        "id: {}\nevent: {}\ndata: {}\n\n",
        event.seq, event.event_type, payload
    ))
}

/// The live SSE body stream: delivers events as frames, skips events at or
/// below `min_seq` (already delivered via the replay), and emits a keepalive
/// comment every 30s when idle. Built on `unfold` so the receiver and the
/// keepalive deadline live in the stream state; both are `!Unpin`, which
/// rules out a hand-rolled poll loop over them.
pub(crate) fn sse_live_stream(
    rx: broadcast::Receiver<GatewayEvent>,
    min_seq: u64,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(
        (rx, min_seq, tokio::time::Instant::now() + KEEPALIVE),
        |(mut rx, min_seq, deadline)| async move {
            loop {
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Ok(event)) if event.seq > min_seq => {
                        let next = tokio::time::Instant::now() + KEEPALIVE;
                        return Some((
                            Ok::<_, std::io::Error>(sse_frame(&event)),
                            (rx, event.seq, next),
                        ));
                    }
                    // At or below min_seq: already delivered via the replay.
                    Ok(Ok(_)) => {}
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(broadcast::error::RecvError::Closed)) => {
                        return None;
                    }
                    Err(_) => {
                        let next = tokio::time::Instant::now() + KEEPALIVE;
                        return Some((
                            Ok(Bytes::from_static(b": keepalive\n\n")),
                            (rx, min_seq, next),
                        ));
                    }
                }
            }
        },
    )
}

/// GET /events: replay from `since` (query or Last-Event-ID header), then
/// stream live events as SSE frames. Subscribe happens before the replay read
/// so no event can fall between the two; `min_seq` dedupes the overlap.
pub async fn events_sse(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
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
    // Subscribe first, then read the ring: events emitted in between are
    // delivered by the receiver AND may appear in the replay. min_seq skips
    // the replayed ones on the live path.
    let rx = state.events.subscribe();
    let replayed: Vec<GatewayEvent> = state.events.replay_since(since, &filter);
    let min_seq = replayed.iter().map(|ev| ev.seq).max().unwrap_or(since);
    let mut body = String::new();
    for event in &replayed {
        body.push_str(&String::from_utf8_lossy(&sse_frame(event)));
    }
    let stream = futures_util::stream::once(async move { Ok(Bytes::from(body)) })
        .chain(sse_live_stream(rx, min_seq));
    match Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .header(CONNECTION, "keep-alive")
        .body(Body::from_stream(stream))
    {
        Ok(resp) => resp,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// ---------------------------------------------------------------------------
// GET /events/ws: WebSocket event stream
// ---------------------------------------------------------------------------

/// Upgrade handler. Auth matches the dashboard socket: a valid bearer header
/// passes immediately; otherwise the first text message must carry
/// {"token": "..."}.
pub async fn events_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !crate::admin::token_required(&state)
        || crate::admin::has_valid_admin_token(&state, &headers)
    {
        return ws
            .on_upgrade(move |socket| ws_serve(socket, state, None))
            .into_response();
    }
    ws.on_upgrade(move |socket| ws_serve_auth(socket, state))
        .into_response()
}

/// Post-upgrade auth for clients without a bearer header: the first text
/// message must be {"token": "..."} within AUTH_TIMEOUT.
async fn ws_serve_auth(mut socket: WebSocket, state: AppState) {
    let ok = match tokio::time::timeout(AUTH_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => {
            let tok = serde_json::from_str::<Value>(&t)
                .ok()
                .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            let mut h = HeaderMap::new();
            if let Ok(val) = format!("Bearer {tok}").parse() {
                h.insert(axum::http::header::AUTHORIZATION, val);
            }
            crate::admin::authorized(&state, &h)
        }
        _ => false,
    };
    if !ok {
        let _ = socket
            .send(Message::Text(
                json!({"type": "error", "error": "unauthorized"})
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    ws_serve(socket, state, None).await;
}

/// The socket loop: stream live events as JSON text frames, honouring client
/// filter updates ({...} or {"subscribe": {...}}) and replaying from `since`
/// when the initial query carries one. Pings keep idle connections alive.
async fn ws_serve(mut socket: WebSocket, state: AppState, initial: Option<EventsQuery>) {
    let mut filter = EventFilter::default();
    let mut initial_since = None;
    if let Some(q) = initial {
        filter = EventFilter::from_query(q.types.as_deref(), q.model, q.slot, q.node, q.task_id);
        initial_since = q.since;
    }
    let mut rx = state.events.subscribe();
    if let Some(seq) = initial_since {
        let replayed = state.events.replay_since(seq, &filter);
        for event in &replayed {
            if socket
                .send(Message::Text(event.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
    let mut ping = tokio::time::interval(KEEPALIVE);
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
                        filter = EventFilter::from_query(q.types.as_deref(), q.model, q.slot, q.node, q.task_id);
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

// ---------------------------------------------------------------------------
// GET /events/wait: one-shot "tell me when X happens"
// ---------------------------------------------------------------------------

/// True when the filter accepts the given type (an empty type list accepts
/// everything).
fn wants(filter: &EventFilter, event_type: &str) -> bool {
    filter.types.is_empty() || events::types_match(&filter.types, event_type)
}

/// One slot entry filtered by the wait query's model/slot/node constraints.
fn slot_matches(query: &WaitQuery, slot: &Value) -> bool {
    if let Some(model) = &query.model {
        if slot.get("model").and_then(Value::as_str) != Some(model.as_str()) {
            return false;
        }
    }
    if let Some(name) = &query.slot {
        if slot.get("name").and_then(Value::as_str) != Some(name.as_str()) {
            return false;
        }
    }
    if let Some(node) = &query.node {
        if slot.get("node").and_then(Value::as_str) != Some(node.as_str()) {
            return false;
        }
    }
    true
}

/// Live snapshot check: does the current scheduler state already satisfy the
/// wait? Returns a synthetic event naming the condition that holds. `slot.open`
/// wants an unheld empty slot, `slot.idle` a ready slot with nothing in
/// flight, `slot.ready` a ready slot with spare concurrency, and
/// `queue.drained` an empty queue (per model when the query names one).
fn snapshot_match(state: &AppState, query: &WaitQuery) -> Option<GatewayEvent> {
    let slots = state.scheduler.snapshot_slots();
    let eligible: Vec<&Value> = slots.iter().filter(|s| slot_matches(query, s)).collect();
    let empty: Vec<&&Value> = eligible
        .iter()
        .filter(|s| {
            s.get("state").and_then(Value::as_str) == Some("empty") && s.get("held_by").is_none()
        })
        .collect();
    let free_slots = empty.len();
    let queued = match &query.model {
        Some(model) => state.scheduler.queued_count(model),
        None => state.scheduler.total_queued(),
    };
    let filter_types = EventFilter::from_query(
        Some(query.types.as_deref().unwrap_or(WAIT_DEFAULT_TYPES)),
        None,
        None,
        None,
        None,
    );
    // slot.open first: the cheapest condition and the most common wait.
    if wants(&filter_types, events::SLOT_OPEN) {
        if let Some(slot) = empty.first() {
            let name = slot.get("name").and_then(Value::as_str);
            return Some(snapshot_event(
                &state.events,
                events::SLOT_OPEN,
                name,
                slot.get("node").and_then(Value::as_str),
                slot.get("model").and_then(Value::as_str),
                free_slots,
                queued,
            ));
        }
    }
    if wants(&filter_types, events::SLOT_IDLE) {
        let idle = eligible.iter().find(|s| {
            s.get("state").and_then(Value::as_str) == Some("ready")
                && s.get("in_flight").and_then(Value::as_u64) == Some(0)
        });
        if let Some(slot) = idle {
            let name = slot.get("name").and_then(Value::as_str);
            return Some(snapshot_event(
                &state.events,
                events::SLOT_IDLE,
                name,
                slot.get("node").and_then(Value::as_str),
                slot.get("model").and_then(Value::as_str),
                free_slots,
                queued,
            ));
        }
    }
    if wants(&filter_types, events::SLOT_READY) {
        let ready = eligible.iter().find(|s| {
            s.get("state").and_then(Value::as_str) == Some("ready")
                && s.get("in_flight").and_then(Value::as_u64)
                    < s.get("max_concurrency").and_then(Value::as_u64)
        });
        if let Some(slot) = ready {
            let name = slot.get("name").and_then(Value::as_str);
            return Some(snapshot_event(
                &state.events,
                events::SLOT_READY,
                name,
                slot.get("node").and_then(Value::as_str),
                slot.get("model").and_then(Value::as_str),
                free_slots,
                queued,
            ));
        }
    }
    if wants(&filter_types, events::QUEUE_DRAINED) && queued == 0 {
        return Some(snapshot_event(
            &state.events,
            events::QUEUE_DRAINED,
            None,
            None,
            query.model.as_deref(),
            free_slots,
            0,
        ));
    }
    None
}

/// True when every requested event type is a live slot/queue snapshot state
/// (where an old ring entry must not mask the current scheduler state).
fn is_snapshot_only(filter: &EventFilter) -> bool {
    !filter.types.is_empty()
        && filter.types.iter().all(|raw| {
            events::expand_type(raw).iter().all(|t| {
                matches!(
                    t.as_str(),
                    events::SLOT_OPEN
                        | events::SLOT_IDLE
                        | events::SLOT_READY
                        | events::QUEUE_DRAINED
                )
            })
        })
}

/// GET /events/wait: resolve immediately from the live snapshot or the replay
/// ring when possible, otherwise hold the request until a matching event
/// arrives or the timeout (default 60s, clamped to 300s) expires.
pub async fn events_wait(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WaitQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let timeout_s = query
        .timeout_s
        .unwrap_or(WAIT_TIMEOUT_DEFAULT)
        .clamp(0.0, WAIT_TIMEOUT_MAX);
    let immediate = query.immediate.unwrap_or(true);
    let filter = EventFilter::from_query(
        Some(query.types.as_deref().unwrap_or(WAIT_DEFAULT_TYPES)),
        query.model.clone(),
        query.slot.clone(),
        query.node.clone(),
        query.task_id.clone(),
    );

    // Subscribe before reading the ring so nothing slips between the two.
    let rx = state.events.subscribe();

    // 1. Immediate resolution (no explicit since): task outcome scan, live
    //    snapshot check for slot/queue waits, or latest matching ring entry
    //    for non-snapshot event types (node.*, task.*, gateway.*).
    if immediate && query.since.is_none() {
        if let Some(task_id) = &query.task_id {
            let done =
                EventFilter::from_query(Some("done"), None, None, None, Some(task_id.clone()));
            if let Some(ev) = state.events.replay_since(0, &done).last().cloned() {
                return wait_response(&state.events, Some((ev, true)));
            }
        } else if let Some(ev) = snapshot_match(&state, &query) {
            return wait_response(&state.events, Some((ev, true)));
        } else if !is_snapshot_only(&filter) {
            if let Some(ev) = state.events.replay_since(0, &filter).last().cloned() {
                return wait_response(&state.events, Some((ev, true)));
            }
        }
    }

    // 2. Replay from the explicit since (or the latest seq, which matches
    //    nothing), then wait reactively: a buffered event resolves the wait
    //    without holding it; a live event wakes the request.
    let since = query.since.unwrap_or_else(|| state.events.latest_seq());
    let result = wait_replay_or_live(&state.events, rx, &filter, since, timeout_s).await;
    wait_response(&state.events, result)
}

/// Replay from `since`, then hold until a matching event arrives or the
/// timeout expires. The bool says whether the match came from the replay ring
/// (true) or a live wake (false); `None` means the deadline passed with no
/// match. Callers subscribe BEFORE reading the ring so events emitted in
/// between are caught by one path or the other.
pub(crate) async fn wait_replay_or_live(
    bus: &EventBus,
    mut rx: broadcast::Receiver<GatewayEvent>,
    filter: &EventFilter,
    since: u64,
    timeout_s: f64,
) -> Option<(GatewayEvent, bool)> {
    let replayed = bus.replay_since(since, filter);
    if let Some(ev) = replayed.last().cloned() {
        return Some((ev, true));
    }
    let mut last_seq = replayed.iter().map(|ev| ev.seq).max().unwrap_or(since);
    let deadline = tokio::time::sleep(Duration::from_secs_f64(timeout_s));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        last_seq = event.seq;
                        if filter.matches(&event) {
                            return Some((event, false));
                        }
                    }
                    // A lagged receiver recovers by replaying from its last
                    // seq; a matching buffered event resolves the wait.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(ev) = bus.replay_since(last_seq, filter).last().cloned() {
                            return Some((ev, false));
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = &mut deadline => break,
        }
    }
    None
}

/// The /events/wait response: a matched event with an `immediate` flag (the
/// match came from the snapshot/replay path rather than a live wake), or the
/// timeout verdict.
pub(crate) fn wait_response(bus: &EventBus, result: Option<(GatewayEvent, bool)>) -> Response {
    let body = match result {
        Some((event, immediate)) => json!({
            "matched": true,
            "immediate": immediate,
            "seq": bus.latest_seq(),
            "event": event,
        }),
        None => json!({"matched": false, "timeout": true, "seq": bus.latest_seq()}),
    };
    (StatusCode::OK, axum::Json(body)).into_response()
}
