// gateway/src/node/node_failover.rs
// Mid-request node failure handling (issue #2). When a backend POST fails
// and the target slot lives on a configured remote node, the node is marked
// down immediately, the failed attempt is recorded and its slot cleaned up,
// and the request is retried exactly once on a healthy sibling. The implicit
// "local" node never fails over: an unreachable local backend keeps the
// reference's plain 502 behavior so single-machine setups are unchanged.
//
// Both the OpenAI-compatible proxy and the native protocol adapters route
// their backend sends and body collects through these helpers, so they
// inherit the behavior without duplicating it.

use std::time::Instant;

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use http_body_util::BodyExt;
use serde_json::{json, Value};

use crate::proxy;
use crate::scheduler::Dispatch;
use crate::state::AppState;
use crate::task_holds::TaskRequest;
use crate::usage::UsageRecord;

/// True when the slot's node is a configured remote node (issue #2): only
/// those fail over. The implicit "local" node keeps single-machine behavior,
/// and a slot whose node vanished from the config does not fail over either.
pub(crate) fn failover_applies(state: &AppState, slot_name: &str) -> bool {
    if !state.scheduler.slot_shard_nodes(slot_name).is_empty() {
        return true;
    }
    let node = state.scheduler.slot_node(slot_name);
    if node == "local" {
        return false;
    }
    state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .contains_key(&node)
}

/// Mark a failed slot's node down and invalidate the slot (issue #2). A
/// mid-request transport failure proves the node unreachable, so the probe
/// threshold would only delay what already happened. Best-effort: the node
/// may already be marked down by the health monitor.
pub(crate) fn mark_failed_slot(state: &AppState, slot_name: &str, reason: &str) {
    let node = state.scheduler.slot_node(slot_name);
    if node == "local" {
        return;
    }
    if state.node_health.mark_node_down_now(&node, reason) {
        eprintln!("locaility-gateway: node '{node}' marked down ({reason})");
    }
    state.scheduler.mark_node_down(&node);
    state.scheduler.invalidate_slot(slot_name);
}

/// The SSE error event for a mid-stream backend failure (issue #2): the
/// client already holds the 200 header, so the failure can only be reported
/// on the stream itself. Shaped like an OpenAI error chunk.
pub(crate) fn stream_error_event(message: &str) -> String {
    let payload = json!({
        "error": {
            "message": message,
            "type": "server_error",
            "code": "node_unavailable",
        }
    });
    format!(
        "data: {}\n\n",
        serde_json::to_string(&payload).unwrap_or_default()
    )
}

/// Send the backend POST with one failover retry (issue #2). The first
/// attempt uses the pure send step so a failure leaves no record or slot
/// side effects behind; on a failure the local backend keeps the plain 502
/// backend_error path, while a configured remote node goes through
/// [`retry_on_sibling`].
///
/// Returns the backend response, the (possibly new) dispatch, the inference
/// clock, and the failed slot name when a retry happened (the caller stamps
/// it into X-LOCAILITY-Failover).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_with_failover(
    state: &AppState,
    dispatch: &Dispatch,
    record: &mut UsageRecord,
    task: Option<&TaskRequest>,
    model: &mut String,
    pool: Option<&str>,
    hint: Option<&crate::lb::RoutingHint>,
    path: &str,
    raw: &Bytes,
    headers: &HeaderMap,
    stream: bool,
    started: Instant,
    in_flight: &mut proxy::InFlightGuard,
) -> Result<
    (
        hyper::Response<hyper::body::Incoming>,
        Dispatch,
        Instant,
        Option<String>,
    ),
    Response,
> {
    // First attempt: pure send, no bookkeeping yet. If the URL or request
    // could not be built, or the transport failed, fall through to the
    // failover path below.
    if let Ok(Some(resp)) = proxy::post_backend_raw(
        state,
        &dispatch.base_url,
        path,
        raw.clone(),
        headers,
        stream,
    )
    .await
    {
        proxy::stamp_record(record, &resp);
        return Ok((resp, dispatch.clone(), started, None));
    }
    // No failover for the local node, unconfigured slots, or strict node pins:
    // the reference's 502 backend_error path (or 503 shard_node_unavailable on sharded slots).
    if hint.is_some_and(|h| h.strict_pin) || !failover_applies(state, &dispatch.slot_name) {
        in_flight.disarm_and_clear_live();
        let shard_nodes = state.scheduler.slot_shard_nodes(&dispatch.slot_name);
        if !shard_nodes.is_empty() {
            return Err(fail_sharded_without_retry(
                state,
                record,
                dispatch,
                model,
                &shard_nodes,
                started,
                "shard transport failure",
            )
            .await);
        }
        return Err(proxy::backend_unreachable(state, record, dispatch, started).await);
    }
    let cleared = hint.map(crate::lb::RoutingHint::without_target);
    retry_on_sibling(
        state,
        dispatch,
        record,
        task,
        model,
        pool,
        cleared.as_ref(),
        path,
        raw,
        headers,
        stream,
        started,
        "transport failure",
        in_flight,
    )
    .await
}

/// Collect a non-stream backend body, retrying once on a healthy sibling
/// when the connection dies mid-response (issue #2). The client holds no
/// bytes of the failed body yet, so a resend is safe. On a successful
/// failover the dispatch is replaced in place with the retry's, so the
/// caller's release, finalize, and live bookkeeping all land on the slot
/// that actually serves the reply. Returns the collected payload and the
/// failed slot name (the caller stamps it into X-LOCAILITY-Failover), or
/// the error response to return to the client.
///
/// `allow_failover` is false when the send already failed over, so the
/// retry never cascades into a second failover.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn collect_or_failover(
    state: &AppState,
    resp: hyper::Response<hyper::body::Incoming>,
    dispatch: &mut Dispatch,
    record: &mut UsageRecord,
    task: Option<&TaskRequest>,
    model: &mut String,
    pool: Option<&str>,
    hint: Option<&crate::lb::RoutingHint>,
    path: &str,
    raw: &Bytes,
    headers: &HeaderMap,
    started: Instant,
    allow_failover: bool,
    in_flight: &mut proxy::InFlightGuard,
) -> Result<(Bytes, Option<String>), Response> {
    if let Ok(collected) = resp.into_body().collect().await {
        return Ok((collected.to_bytes(), None));
    }
    // No failover for the local node, unconfigured slots, strict pins, and none
    // when the send already failed over: plain 502.
    if !allow_failover
        || hint.is_some_and(|h| h.strict_pin)
        || !failover_applies(state, &dispatch.slot_name)
    {
        in_flight.disarm_and_clear_live();
        let shard_nodes = state.scheduler.slot_shard_nodes(&dispatch.slot_name);
        if !shard_nodes.is_empty() {
            return Err(fail_sharded_without_retry(
                state,
                record,
                dispatch,
                model,
                &shard_nodes,
                started,
                "mid-response shard drop",
            )
            .await);
        }
        return Err(proxy::backend_unreachable(state, record, dispatch, started).await);
    }
    let cleared = hint.map(crate::lb::RoutingHint::without_target);
    let (retry_resp, retry_dispatch, retry_started, failed_slot) = retry_on_sibling(
        state,
        dispatch,
        record,
        task,
        model,
        pool,
        cleared.as_ref(),
        path,
        raw,
        headers,
        false,
        started,
        "mid-response failure",
        in_flight,
    )
    .await?;
    // The retry took over: the caller's dispatch is now the retry's, so the
    // slot that serves the reply is the one released and finalized.
    *dispatch = retry_dispatch;
    // The retry's body may also die mid-transfer: no further failover.
    match retry_resp.into_body().collect().await {
        Ok(collected) => Ok((collected.to_bytes(), failed_slot)),
        Err(_) => {
            in_flight.disarm_and_clear_live();
            Err(proxy::backend_unreachable(state, record, dispatch, retry_started).await)
        }
    }
}

async fn fail_sharded_without_retry(
    state: &AppState,
    record: &mut UsageRecord,
    failed: &Dispatch,
    model: &str,
    shard_nodes: &[String],
    started: Instant,
    reason: &str,
) -> Response {
    state.lb.record_error(&failed.slot_name, model);
    record.status = Some(StatusCode::SERVICE_UNAVAILABLE.as_u16() as i64);
    record.outcome = Some("shard_node_unavailable".to_string());
    record.latency_ms = Some(started.elapsed().as_millis() as i64);
    state.usage.append(record.clone()).await;
    state.scheduler.release(&failed.slot_name);
    state.live.remove_slot(&failed.slot_name);
    let dropped = crate::sharding::health::mark_failed_sharded_slot(
        state,
        &failed.slot_name,
        shard_nodes,
        reason,
    );
    crate::sharding::health::shard_unavailable_response(&dropped, model, &failed.slot_name)
}

/// Record a failed attempt, clean its slot up, and retry the request once on
/// a healthy sibling (issue #2), falling back to the next healthy member of
/// `pool` when no sibling holds the failed model (issue #78). The failed slot
/// is excluded from placement on top of its node being marked down; a second
/// failure takes the plain 502 path, so the retry never cascades.
#[allow(clippy::too_many_arguments)]
async fn retry_on_sibling(
    state: &AppState,
    failed: &Dispatch,
    record: &mut UsageRecord,
    task: Option<&TaskRequest>,
    model: &mut String,
    pool: Option<&str>,
    hint: Option<&crate::lb::RoutingHint>,
    path: &str,
    raw: &Bytes,
    headers: &HeaderMap,
    stream: bool,
    failed_started: Instant,
    reason: &str,
    in_flight: &mut proxy::InFlightGuard,
) -> Result<
    (
        hyper::Response<hyper::body::Incoming>,
        Dispatch,
        Instant,
        Option<String>,
    ),
    Response,
> {
    // Record the failed attempt, then clean the slot up: release first
    // (in-flight count back to zero), then mark the node down so release's
    // down-node cleanup empties the slot, and invalidate it as well.
    in_flight.disarm_and_clear_live();
    let shard_nodes = state.scheduler.slot_shard_nodes(&failed.slot_name);
    let is_sharded = !shard_nodes.is_empty();
    state.lb.record_error(&failed.slot_name, model);
    record.status = Some(if is_sharded {
        StatusCode::SERVICE_UNAVAILABLE.as_u16() as i64
    } else {
        StatusCode::BAD_GATEWAY.as_u16() as i64
    });
    record.outcome = Some(if is_sharded {
        "shard_node_unavailable".to_string()
    } else {
        "backend_error".to_string()
    });
    record.latency_ms = Some(failed_started.elapsed().as_millis() as i64);
    state.usage.append(record.clone()).await;
    state.scheduler.release(&failed.slot_name);
    state.live.remove_slot(&failed.slot_name);
    let dropped_shard_node = if is_sharded {
        let dropped = crate::sharding::health::mark_failed_sharded_slot(
            state,
            &failed.slot_name,
            &shard_nodes,
            reason,
        );
        state
            .controller
            .unload_or_reap(None, &failed.slot_name)
            .await;
        Some(dropped)
    } else {
        mark_failed_slot(state, &failed.slot_name, reason);
        None
    };

    // Reset the record for the retry: the failed attempt has its own row.
    record.status = None;
    record.outcome = None;
    record.latency_ms = None;
    record.slot = None;
    record.queue_ms = None;

    // Retry once on a healthy sibling of the same model; if none exists and the
    // request came through a virtual pool, fail over once to the next healthy
    // pool member (single retry cap preserved).
    let mut switched_model = false;
    let (mut retry_dispatch, _retry_guard, retry_started) = match proxy::acquire_dispatch_excluding(
        state,
        model,
        record,
        task,
        std::slice::from_ref(&failed.slot_name),
        hint,
    )
    .await
    {
        Ok(triple) => triple,
        Err(err_resp) => {
            let fallback = pool.and_then(|p| crate::pools::next_failover_member(state, p, model));
            let Some(fallback_model) = fallback else {
                if let Some(ref dropped) = dropped_shard_node {
                    return Err(crate::sharding::health::shard_unavailable_response(
                        dropped,
                        model,
                        &failed.slot_name,
                    ));
                }
                return Err(err_resp);
            };
            state.lb.note_pool_overflow();
            record.status = None;
            record.outcome = None;
            record.latency_ms = None;
            record.slot = None;
            record.queue_ms = None;
            record.model = Some(fallback_model.clone());
            match proxy::acquire_dispatch_excluding(
                state,
                &fallback_model,
                record,
                task,
                std::slice::from_ref(&failed.slot_name),
                hint,
            )
            .await
            {
                Ok(triple) => {
                    *model = fallback_model;
                    switched_model = true;
                    triple
                }
                Err(fallback_err) => {
                    if let Some(ref dropped) = dropped_shard_node {
                        return Err(crate::sharding::health::shard_unavailable_response(
                            dropped,
                            model,
                            &failed.slot_name,
                        ));
                    }
                    return Err(fallback_err);
                }
            }
        }
    };
    if switched_model {
        retry_dispatch.route_kind = crate::lb::ROUTE_POOL_OVERFLOW;
        in_flight.set_model(model);
    }
    in_flight.rearm_with_live(state, &retry_dispatch, model, retry_started);
    // The retry slot may serve the model under a different name (hook
    // runtimes) or a different pool member; rewrite the body's model field
    // using bounded RFC 8259 parsing (skips binary multipart payloads cleanly).
    let mut retry_raw = raw.clone();
    if raw.trim_ascii_start().starts_with(b"{") {
        if let Ok(mut parsed) = crate::safe_json::parse_bounded_json_object_with_limits(
            raw,
            64 * 1024 * 1024,
            64,
            16_384,
        ) {
            if switched_model {
                let target_name = retry_dispatch
                    .api_model
                    .as_deref()
                    .unwrap_or(model.as_str());
                if let Some(obj) = parsed.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(target_name.to_string()));
                }
                retry_raw = Bytes::from(serde_json::to_vec(&parsed).unwrap_or_default());
            } else if let Some(rewritten) =
                proxy::rewrite_api_model(&mut parsed, retry_dispatch.api_model.as_deref(), model)
            {
                retry_raw = rewritten;
            }
        }
    }
    match proxy::post_backend_raw(
        state,
        &retry_dispatch.base_url,
        path,
        retry_raw,
        headers,
        stream,
    )
    .await
    {
        Ok(Some(resp)) => {
            proxy::stamp_record(record, &resp);
            Ok((
                resp,
                retry_dispatch,
                retry_started,
                Some(failed.slot_name.clone()),
            ))
        }
        // The retry failed too: no further failover, plain 502.
        Ok(None) | Err(_) => {
            in_flight.disarm_and_clear_live();
            Err(proxy::backend_unreachable(state, record, &retry_dispatch, retry_started).await)
        }
    }
}
