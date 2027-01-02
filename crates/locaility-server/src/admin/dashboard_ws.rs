// crates/locaility-server/src/admin/dashboard_ws.rs
//! GET /dashboard/ws: live dashboard updates over WebSocket.
//!
//! The server pushes a snapshot of health, slots, queue, and usage whenever
//! the snapshot changes (checked once per second, and immediately when the
//! gateway event bus reports a task lifecycle or slot event, issue #34) and a
//! light heartbeat every 15 seconds. Auth matches the admin endpoints: when an
//! admin token is configured, the client must send {"token": "..."} as its
//! first text message within 5 seconds. Browser WebSocket clients cannot set
//! an Authorization header, so the token travels in the first message instead
//! of the URL, where it would end up in logs.
//!
//! The snapshot also carries a "live" payload (issue #17): the prompt and
//! output of the slots that are running right now. It is only filled in for
//! clients that pass live::is_live_allowed (loopback peer or valid admin
//! token, with dashboard.live_content on); everyone else gets the fixed
//! disabled shape. While slots are serving, live-view change notifications
//! push {"type": "live", ...} messages, coalesced to at most one per 100ms.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::state::AppState;

const CHECK_EVERY: Duration = Duration::from_secs(1);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Live-view pushes are coalesced to at most one per this window, so a busy
/// stream cannot flood the socket.
const LIVE_THROTTLE: Duration = Duration::from_millis(100);
/// Event-bus wake-ups are coalesced to at most one snapshot push per this
/// window, so a burst of task events cannot spin the socket (issue #34).
const BUS_THROTTLE: Duration = Duration::from_millis(250);

/// The live state the dashboard shows, in the same shapes as the REST endpoints.
/// `live` is the pre-built live-view payload (see [`live_payload`]).
pub async fn snapshot(state: &AppState, live: Value) -> String {
    let (slots_n, idle, nodes_n, rates, model_details) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.slots.len(),
            cfg.gateway.idle_timeout_s,
            cfg.nodes.len(),
            (
                cfg.gateway.cloud_input_usd_per_1m,
                cfg.gateway.cloud_output_usd_per_1m,
            ),
            crate::model_display::model_display_map(&cfg),
        )
    };
    let usage = state
        .usage
        .report_with_rates(None, "model", rates.0, rates.1)
        .await;
    // Persistent task holds and the task queue (issue #16), in the same shapes
    // as GET /admin/queue so the dashboard Queue card can show them. Each hold
    // carries the node its slot lives on (issue #51).
    let holds = crate::scheduler::attribute_holds_to_nodes(
        &state.scheduler,
        state.task_holds.list_holds().await.unwrap_or_default(),
    );
    let mut task_queue = state.task_holds.list_queue().await.unwrap_or_default();
    {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        crate::mode_display::enrich_task_queue_entries(&cfg, &mut task_queue);
    }
    let (queued, running) = state.scheduler.queued_and_running();
    // Node topology (issue #33): the local host summary plus enriched worker
    // entries, in the same shape as GET /admin/nodes.
    let (host, nodes) = crate::node_view::build_nodes_payload(state);
    let scorecards = host
        .get("scorecards")
        .cloned()
        .unwrap_or_else(|| crate::admin_scorecard_view::build_scorecards_snapshot(state));
    let mut snap_slots = state.scheduler.snapshot_slots();
    crate::model_display::attach_model_details(&mut snap_slots, &model_details);
    let sharded_models = crate::sharding::view::build_public_sharded_models(state);
    let locks = crate::control::locks::compute_locks(state).await;
    json!({
        "type": "snapshot",
        "health": {
            "status": "ok",
            "version": crate::kit::VERSION,
            "slots": slots_n,
            "queued": queued,
            "running": running,
            "idle_timeout_s": idle,
            "nodes": nodes_n,
            "sharded_models": sharded_models,
        },
        "slots": {"slots": snap_slots, "model_details": &model_details},
        "model_details": &model_details,
        "queue": state.scheduler.snapshot_queue(),
        "host": host,
        "nodes": nodes,
        "scorecards": scorecards,
        "holds": holds,
        "task_queue": task_queue,
        "usage": usage,
        "live": live,
        // Reserve preset and the app-guard assessment (issue #22). The
        // assessment quantizes app memory to whole GiB, so it only changes
        // when an app starts/stops or crosses a GiB boundary: no push churn.
        "resources": crate::resources::snapshot(&crate::resources::state_dir()),
        "control": {
            "locks": locks,
            "staged": state.control.snapshot_staged(),
            "recent": state.control.recent_outcomes(),
            "restart_required": state.control.restart_pending(),
        },
    })
    .to_string()
}

/// The live-view payload for one client (issue #17): prompt and output
/// content only when `allowed` (live::is_live_allowed passed); otherwise a
/// fixed disabled shape that leaks nothing.
pub fn live_payload(state: &AppState, allowed: bool) -> Value {
    if allowed {
        state
            .usage
            .reconcile_interrupted_completions(&state.queue_store);
        let (mut upcoming, mut interrupted) = state.queue_store.snapshot_json();
        let details = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            let d = crate::model_display::model_display_map(&cfg);
            crate::mode_display::enrich_queued_prompt_entries(&cfg, &mut upcoming, &d);
            crate::mode_display::enrich_queued_prompt_entries(&cfg, &mut interrupted, &d);
            d
        };
        let mut live_slots = state.live.snapshot();
        crate::model_display::attach_model_details(&mut live_slots, &details);
        json!({
            "enabled": true,
            "max_lines": state.live.max_lines(),
            "slots": live_slots,
            "upcoming": upcoming,
            "interrupted": interrupted,
            "model_details": details,
        })
    } else {
        json!({"enabled": false, "slots": [], "upcoming": [], "interrupted": []})
    }
}

/// Push the snapshot when it changed since the last push, resetting
/// `since_beat` so the heartbeat waits a full window after a real update.
/// Returns false when the socket write failed (connection gone).
async fn push_if_changed(
    socket: &mut WebSocket,
    state: &AppState,
    live_allowed: bool,
    last: &mut String,
    since_beat: &mut Duration,
) -> bool {
    let now = snapshot(state, live_payload(state, live_allowed)).await;
    if now == *last {
        return true;
    }
    *last = now;
    *since_beat = Duration::ZERO;
    socket
        .send(Message::Text(last.clone().into()))
        .await
        .is_ok()
}

/// Upgrade handler. A request that already carries a valid bearer header is
/// accepted right away; otherwise the first message must carry the token.
pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
) -> Response {
    let has_token = crate::admin::has_valid_admin_token(&state, &headers);
    let pre_authed = !crate::admin::token_required(&state) || has_token;
    ws.on_upgrade(move |socket| {
        serve(
            socket,
            state,
            pre_authed,
            has_token,
            peer.0.ip().is_loopback(),
        )
    })
    .into_response()
}

async fn serve(
    mut socket: WebSocket,
    state: AppState,
    pre_authed: bool,
    mut has_token: bool,
    peer_loopback: bool,
) {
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
        has_token = true;
    }
    // Live view (issue #17): decide once per connection whether this client
    // may see prompt/output content, then subscribe to change notifications.
    let enabled = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .dashboard_live_content_enabled();
    let live_allowed = crate::live::is_live_allowed(
        enabled,
        peer_loopback,
        crate::admin::token_required(&state),
        has_token,
    );
    let mut live_rx = state.live.subscribe();
    let mut queue_rx = state.queue_store.subscribe();
    let mut live_dirty = false;
    let mut last = snapshot(&state, live_payload(&state, live_allowed)).await;
    if socket
        .send(Message::Text(last.clone().into()))
        .await
        .is_err()
    {
        return;
    }
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let mut live_tick = tokio::time::interval(LIVE_THROTTLE);
    live_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    live_tick.tick().await;
    // Event bus wake (issue #34): task lifecycle and slot events push the
    // snapshot immediately instead of waiting for the next 1s tick.
    let mut bus_rx = state.events.subscribe();
    let mut bus_tick = tokio::time::interval(BUS_THROTTLE);
    bus_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    bus_tick.tick().await;
    let mut bus_dirty = false;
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
                since_beat += CHECK_EVERY;
                if !push_if_changed(&mut socket, &state, live_allowed, &mut last, &mut since_beat).await {
                    return;
                }
                if since_beat >= HEARTBEAT_EVERY {
                    since_beat = Duration::ZERO;
                    let beat = json!({"type": "heartbeat"}).to_string();
                    if socket.send(Message::Text(beat.into())).await.is_err() { return; }
                }
            }
            // A task started, completed, or failed (issue #34): mark the
            // snapshot dirty. The throttled tick below pushes it at most
            // every BUS_THROTTLE, so a burst of events cannot spin the socket.
            bus_ev = bus_rx.recv() => {
                match bus_ev {
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        bus_dirty = true;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = bus_tick.tick(), if bus_dirty => {
                bus_dirty = false;
                if !push_if_changed(&mut socket, &state, live_allowed, &mut last, &mut since_beat).await {
                    return;
                }
            }
            // A slot started, streamed, or finished: mark the live view dirty.
            // Lagged receivers must still mark dirty so bursts of >128 token
            // chunks never drop the latest live state.
            live = live_rx.recv(), if live_allowed => {
                match live {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        live_dirty = true;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            // A queued prompt arrived, started, cancelled, or was dismissed
            // (issues #45, #46): mark the live view dirty so Upcoming updates.
            q_ev = queue_rx.recv(), if live_allowed => {
                match q_ev {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        live_dirty = true;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = live_tick.tick(), if live_allowed => {
                if live_dirty {
                    live_dirty = false;
                    let mut msg = live_payload(&state, true);
                    if let Some(obj) = msg.as_object_mut() {
                        obj.insert("type".to_string(), json!("live"));
                    }
                    if socket.send(Message::Text(msg.to_string().into())).await.is_err() { return; }
                }
            }
        }
    }
}
