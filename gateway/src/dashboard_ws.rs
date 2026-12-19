//! GET /dashboard/ws: live dashboard updates over WebSocket.
//!
//! The server pushes a snapshot of health, slots, queue, and usage whenever
//! the snapshot changes (checked once per second) and a light heartbeat every
//! 15 seconds. Auth matches the admin endpoints: when an admin token is
//! configured, the client must send {"token": "..."} as its first text
//! message within 5 seconds. Browser WebSocket clients cannot set an
//! Authorization header, so the token travels in the first message instead of
//! the URL, where it would end up in logs.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::state::AppState;

const CHECK_EVERY: Duration = Duration::from_secs(1);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);

/// The live state the dashboard shows, in the same shapes as the REST endpoints.
pub(crate) async fn snapshot(state: &AppState) -> String {
    let (slots_n, idle, rates) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.slots.len(),
            cfg.gateway.idle_timeout_s,
            (
                cfg.gateway.cloud_input_usd_per_1m,
                cfg.gateway.cloud_output_usd_per_1m,
            ),
        )
    };
    let usage = state
        .usage
        .report_with_rates(None, "model", rates.0, rates.1)
        .await;
    // Persistent task holds and the task queue (issue #16), in the same shapes
    // as GET /admin/queue so the dashboard Queue card can show them.
    let holds = state.task_holds.list_holds().await.unwrap_or_default();
    let task_queue = state.task_holds.list_queue().await.unwrap_or_default();
    json!({
        "type": "snapshot",
        "health": {
            "status": "ok",
            "version": crate::kit::VERSION,
            "slots": slots_n,
            "queued": state.scheduler.total_queued(),
            "idle_timeout_s": idle,
        },
        "slots": {"slots": state.scheduler.snapshot_slots()},
        "queue": state.scheduler.snapshot_queue(),
        "holds": holds,
        "task_queue": task_queue,
        "usage": usage,
    })
    .to_string()
}

/// Upgrade handler. A request that already carries a valid bearer header is
/// accepted right away; otherwise the first message must carry the token.
pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let pre_authed =
        !crate::admin::token_required(&state) || crate::admin::authorized(&state, &headers);
    ws.on_upgrade(move |socket| serve(socket, state, pre_authed))
        .into_response()
}

async fn serve(mut socket: WebSocket, state: AppState, pre_authed: bool) {
    if !pre_authed {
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
    }
    let mut last = snapshot(&state).await;
    if socket
        .send(Message::Text(last.clone().into()))
        .await
        .is_err()
    {
        return;
    }
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.tick().await;
    let mut since_beat = Duration::ZERO;
    loop {
        tokio::select! {
            msg = socket.recv() => {
                match msg {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() { return; }
                    }
                    _ => {}
                }
            }
            _ = tick.tick() => {
                let now = snapshot(&state).await;
                since_beat += CHECK_EVERY;
                if now != last {
                    last = now;
                    since_beat = Duration::ZERO;
                    if socket.send(Message::Text(last.clone().into())).await.is_err() { return; }
                } else if since_beat >= HEARTBEAT_EVERY {
                    since_beat = Duration::ZERO;
                    let beat = json!({"type": "heartbeat"}).to_string();
                    if socket.send(Message::Text(beat.into())).await.is_err() { return; }
                }
            }
        }
    }
}
