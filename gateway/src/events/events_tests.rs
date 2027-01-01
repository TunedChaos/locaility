// gateway/src/events/events_tests.rs
//! Tests for the gateway event system (issue #34): the in-process bus,
//! filter parsing and matching, event field building, the shared wait/SSE
//! helpers, scheduler node transitions, and the CLI flag parsing for
//! `llm-ask` and `llm-use wait`. HTTP-level tests live in
//! `events_http_tests.rs` and I/O tests in `events_io_tests.rs`. Addresses
//! use the TEST-NET ranges only; no private IPs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::cli_ask::parse_ask_args;
use crate::cli_wait::parse_args as parse_wait_args;
use crate::config::{Config, SlotConfig};
use crate::controller::Controller;
use crate::events::{
    expand_type, snapshot_event, type_matches, types_match, EventBus, EventFields, EventFilter,
    EVENT_CAP, NODE_DOWN, NODE_UP, SLOT_OPEN, SLOT_READY, TASK_CANCELLED, TASK_COMPLETED,
    TASK_FAILED,
};
use crate::events_http::{wait_replay_or_live, wait_response};
use crate::node;
use crate::node_transport;
use crate::scheduler::{Scheduler, SlotState};
use crate::state::AppState;

use self::http_tests::json_body;

// HTTP-level tests (loopback servers, SSE, WebSocket upgrade, admin
// handlers) and I/O tests (webhook registry, dispatch, Unix socket) live in
// sibling modules so this file stays focused on unit-level behavior.
#[path = "events_http_tests.rs"]
mod http_tests;
#[path = "events_io_tests.rs"]
mod io_tests;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Unique-ish counter for temp paths so parallel tests never collide.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A fresh temp directory for one test (UsageDb, TaskHolds, unix sockets).
fn temp_dir(tag: &str) -> std::path::PathBuf {
    let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("locaility-events-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// An AppState for direct handler calls: default config, static controller,
/// SQLite files under a fresh temp dir.
fn app_state() -> AppState {
    let dir = temp_dir("state");
    let cfg = Arc::new(std::sync::RwLock::new(Config::default()));
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).expect("usage db"));
    let holds = crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5)
        .expect("task holds");
    AppState::new(cfg, sched, Controller::Static, usage, holds, None)
}

// ---------------------------------------------------------------------------
// EventBus
// ---------------------------------------------------------------------------

#[test]
fn bus_seq_monotonic_from_one() {
    let bus = EventBus::new();
    assert_eq!(bus.latest_seq(), 0);
    assert_eq!(bus.emit("slot.open", json!({})).seq, 1);
    assert_eq!(bus.emit("task.completed", json!({})).seq, 2);
    assert_eq!(bus.latest_seq(), 2);
}

#[test]
fn bus_ring_evicts_oldest_at_cap() {
    let bus = EventBus::new();
    for i in 0..(EVENT_CAP + 10) {
        bus.emit("slot.open", json!({"i": i}));
    }
    let all = bus.replay_since(0, &EventFilter::default());
    assert_eq!(all.len(), EVENT_CAP);
    assert_eq!(all.first().expect("first").seq, 11);
    assert_eq!(all.last().expect("last").seq, (EVENT_CAP + 10) as u64);
}

#[test]
fn bus_replay_filters_and_orders_oldest_first() {
    let bus = EventBus::new();
    bus.emit("slot.open", json!({}));
    bus.emit("task.completed", json!({}));
    bus.emit("slot.ready", json!({}));
    let filter = EventFilter::from_query(Some("slot.*"), None, None, None, None);
    let got = bus.replay_since(1, &filter);
    assert_eq!(got.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3]);
    let all = bus.replay_since(0, &EventFilter::default());
    assert_eq!(all.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
}

#[test]
fn bus_emit_fields_carries_context_and_serializes() {
    let bus = EventBus::new();
    let ev = bus.emit_fields(
        "task.started",
        EventFields::new()
            .slot(Some("s1"))
            .node(Some("gpu-a"))
            .model(Some("m"))
            .task(Some("t9"))
            .request(Some("r9"))
            .counts(3, 2),
        json!({"k": "v"}),
    );
    assert_eq!(ev.slot.as_deref(), Some("s1"));
    assert_eq!(ev.node.as_deref(), Some("gpu-a"));
    assert_eq!(ev.model.as_deref(), Some("m"));
    assert_eq!(ev.task_id.as_deref(), Some("t9"));
    assert_eq!(ev.request_id.as_deref(), Some("r9"));
    assert_eq!(ev.free_slots, 3);
    assert_eq!(ev.queued, 2);
    assert_eq!(ev.detail["k"], "v");
    assert!(!ev.ts.is_empty());
    let v = serde_json::to_value(&ev).expect("serialize");
    assert_eq!(v["type"], "task.started");
    assert!(v.get("request_id").is_some());
    // None context fields are skipped, not nulled.
    let plain = bus.emit("node.ready", json!({}));
    let v = serde_json::to_value(&plain).expect("serialize");
    assert!(v.get("task_id").is_none());
    assert!(v.get("request_id").is_none());
}

#[tokio::test]
async fn bus_subscribe_receives_live_events() {
    let bus = Arc::new(EventBus::new());
    let mut rx = bus.subscribe();
    let bus2 = Arc::clone(&bus);
    tokio::spawn(async move {
        bus2.emit("node.ready", json!({}));
    });
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("recv timeout")
        .expect("recv");
    assert_eq!(ev.event_type, "node.ready");
}

#[test]
fn event_matches_task_only_on_exact_id() {
    let bus = EventBus::new();
    let ev = bus.emit_fields(
        "task.completed",
        EventFields::new().task(Some("t9")),
        json!({}),
    );
    assert!(ev.matches_task("t9"));
    assert!(!ev.matches_task("other"));
    let plain = bus.emit("task.completed", json!({}));
    assert!(!plain.matches_task("t9"));
}

// ---------------------------------------------------------------------------
// Type expansion and matching
// ---------------------------------------------------------------------------

#[test]
fn expand_type_maps_aliases() {
    assert_eq!(expand_type("open"), vec![SLOT_OPEN]);
    assert_eq!(expand_type("idle"), vec!["slot.idle"]);
    assert_eq!(expand_type("ready"), vec![SLOT_READY]);
    assert_eq!(expand_type("loading"), vec!["slot.loading"]);
    assert_eq!(expand_type("error"), vec!["slot.error"]);
    assert_eq!(expand_type("drained"), vec!["queue.drained"]);
    assert_eq!(expand_type("completed"), vec![TASK_COMPLETED]);
    assert_eq!(expand_type("failed"), vec![TASK_FAILED]);
    assert_eq!(expand_type("cancelled"), vec![TASK_CANCELLED]);
    assert_eq!(expand_type("draining"), vec!["node.draining"]);
    assert_eq!(expand_type("  ready  "), vec![SLOT_READY]);
    // Unknown types (including wildcards) pass through untouched.
    assert_eq!(expand_type("slot.*"), vec!["slot.*"]);
    assert_eq!(expand_type("gateway.ready"), vec!["gateway.ready"]);
}

#[test]
fn expand_type_done_fans_out_to_all_terminal_outcomes() {
    let got = expand_type("done");
    assert_eq!(got.len(), 3);
    assert!(got.contains(&TASK_COMPLETED.to_string()));
    assert!(got.contains(&TASK_FAILED.to_string()));
    assert!(got.contains(&TASK_CANCELLED.to_string()));
}

#[test]
fn type_matches_exact_and_prefix_wildcard() {
    assert!(type_matches("slot.open", "slot.open"));
    assert!(type_matches("slot.*", "slot.open"));
    assert!(type_matches("task.*", "task.completed"));
    assert!(!type_matches("slot.*", "slotx.open"));
    assert!(!type_matches("slot.*", "task.open"));
    assert!(!type_matches("slot.open", "slot.ready"));
    assert!(!type_matches("*", "slot.open"));
}

#[test]
fn types_match_expands_every_pattern() {
    assert!(types_match(&["done".to_string()], "task.failed"));
    assert!(types_match(&["done".to_string()], "task.completed"));
    assert!(types_match(
        &["open".to_string(), "task.completed".to_string()],
        "task.completed"
    ));
    assert!(types_match(&["slot.*".to_string()], "slot.idle"));
    assert!(!types_match(&["open".to_string()], "task.open"));
    assert!(!types_match(&[], "slot.open"));
}
// ---------------------------------------------------------------------------
// EventFilter and EventFields
// ---------------------------------------------------------------------------

#[test]
fn filter_from_query_trims_and_drops_empties() {
    let f = EventFilter::from_query(
        Some("slot.open, task.completed ,"),
        Some("m".to_string()),
        Some(String::new()),
        None,
        Some("".to_string()),
    );
    assert_eq!(f.types, vec!["slot.open", "task.completed"]);
    assert_eq!(f.model.as_deref(), Some("m"));
    assert!(f.slot.is_none());
    assert!(f.node.is_none());
    assert!(f.task_id.is_none());
    let empty = EventFilter::from_query(None, None, None, None, None);
    assert!(empty.types.is_empty());
    assert!(empty.model.is_none());
}

#[test]
fn filter_matches_respects_every_constraint() {
    let bus = EventBus::new();
    let hit = bus.emit_fields(
        "task.completed",
        EventFields::new()
            .slot(Some("s1"))
            .node(Some("gpu-a"))
            .model(Some("m"))
            .task(Some("t9")),
        json!({}),
    );
    let miss = bus.emit("task.completed", json!({}));
    let f = EventFilter::from_query(
        Some("task.completed"),
        Some("m".to_string()),
        Some("s1".to_string()),
        Some("gpu-a".to_string()),
        Some("t9".to_string()),
    );
    assert!(f.matches(&hit));
    assert!(!f.matches(&miss));
    // A model mismatch alone rejects.
    let other_model = EventFilter::from_query(None, Some("other".to_string()), None, None, None);
    assert!(!other_model.matches(&hit));
    // Empty types match any type.
    let any = EventFilter::from_query(None, None, None, None, None);
    assert!(any.matches(&miss));
    assert!(any.matches(&hit));
}

#[test]
fn fields_builder_drops_empty_strings() {
    let f = EventFields::new()
        .slot(Some(""))
        .node(None::<&str>)
        .model(Some("m"))
        .task(Some(String::new()));
    assert!(f.slot.is_none());
    assert!(f.node.is_none());
    assert_eq!(f.model.as_deref(), Some("m"));
    assert!(f.task_id.is_none());
    assert_eq!(f.free_slots, 0);
    assert_eq!(f.queued, 0);
}

#[test]
fn snapshot_event_reflects_bus_state_and_counts() {
    let bus = EventBus::new();
    bus.emit("slot.open", json!({}));
    let snap = snapshot_event(
        &bus,
        "slot.open",
        Some("s1"),
        Some("gpu-a"),
        Some("m"),
        2,
        1,
    );
    assert_eq!(snap.seq, bus.latest_seq());
    assert_eq!(snap.detail, json!({"reason": "snapshot"}));
    assert_eq!(snap.free_slots, 2);
    assert_eq!(snap.queued, 1);
    assert_eq!(snap.slot.as_deref(), Some("s1"));
    assert_eq!(snap.node.as_deref(), Some("gpu-a"));
    assert_eq!(snap.model.as_deref(), Some("m"));
    assert!(snap.task_id.is_none());
}

// ---------------------------------------------------------------------------
// wait_replay_or_live / wait_response (shared by gateway and node waits)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wait_resolves_from_ring_as_immediate() {
    let bus = EventBus::new();
    bus.emit("slot.open", json!({}));
    let rx = bus.subscribe();
    let filter = EventFilter::from_query(Some("slot.*"), None, None, None, None);
    let got = wait_replay_or_live(&bus, rx, &filter, 0, 1.0).await;
    let (ev, immediate) = got.expect("match");
    assert!(immediate);
    assert_eq!(ev.event_type, "slot.open");
    assert_eq!(ev.seq, 1);
}

#[tokio::test]
async fn wait_resolves_from_live_wake() {
    let bus = Arc::new(EventBus::new());
    let rx = bus.subscribe();
    let bus2 = Arc::clone(&bus);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        bus2.emit("task.completed", json!({}));
    });
    let filter = EventFilter::from_query(Some("task.completed"), None, None, None, None);
    let got = wait_replay_or_live(&bus, rx, &filter, 0, 2.0).await;
    let (ev, immediate) = got.expect("live wake");
    assert!(!immediate);
    assert_eq!(ev.event_type, "task.completed");
}

#[tokio::test]
async fn wait_times_out_with_none() {
    let bus = EventBus::new();
    let rx = bus.subscribe();
    let filter = EventFilter::from_query(Some("task.completed"), None, None, None, None);
    assert!(wait_replay_or_live(&bus, rx, &filter, 0, 0.2)
        .await
        .is_none());
}

#[tokio::test]
async fn wait_ignores_replay_below_since() {
    let bus = EventBus::new();
    bus.emit("slot.open", json!({}));
    let rx = bus.subscribe();
    let filter = EventFilter::from_query(Some("slot.*"), None, None, None, None);
    // since covers the only ring event: nothing matches, short timeout.
    assert!(wait_replay_or_live(&bus, rx, &filter, 1, 0.2)
        .await
        .is_none());
}

#[tokio::test]
async fn wait_response_json_shapes() {
    let bus = EventBus::new();
    let ev = bus.emit("slot.open", json!({}));
    let v = json_body(wait_response(&bus, Some((ev.clone(), true)))).await;
    assert_eq!(v["matched"], true);
    assert_eq!(v["immediate"], true);
    assert_eq!(v["seq"], 1);
    assert_eq!(v["event"]["seq"], ev.seq);
    assert_eq!(v["event"]["type"], "slot.open");
    let v = json_body(wait_response(&bus, None)).await;
    assert_eq!(v["matched"], false);
    assert_eq!(v["timeout"], true);
    assert_eq!(v["seq"], 1);
}

// ---------------------------------------------------------------------------
// Scheduler transitions emit node/slot events (issue #34)
// ---------------------------------------------------------------------------

fn slot_cfg(name: &str, node: &str) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        node: Some(node.to_string()),
        ..Default::default()
    }
}

fn busy_slot(sched: &Scheduler, idx: usize) {
    let mut st = sched.inner.state.lock().unwrap_or_else(|e| e.into_inner());
    st.slots[idx].state = SlotState::Ready;
    st.slots[idx].model = Some("m".to_string());
    st.slots[idx].loaded_at = Some(0.0);
}

#[test]
fn scheduler_node_down_empties_slots_and_emits() {
    let bus = Arc::new(EventBus::new());
    let cfg = Arc::new(std::sync::RwLock::new(Config {
        runtime: "static".to_string(),
        slots: vec![slot_cfg("s1", "gpu-a")],
        ..Default::default()
    }));
    let sched = Scheduler::new(cfg, Controller::Static);
    sched.attach_events(Arc::clone(&bus));
    busy_slot(&sched, 0);
    sched.mark_node_down("gpu-a");
    let all = bus.replay_since(0, &EventFilter::default());
    let types: Vec<&str> = all.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(types, vec![NODE_DOWN, SLOT_OPEN]);
    assert_eq!(all[0].node.as_deref(), Some("gpu-a"));
    assert_eq!(all[1].slot.as_deref(), Some("s1"));
    let st = sched.inner.state.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(st.slots[0].state, SlotState::Empty);
    assert!(st.slots[0].model.is_none());
    assert!(st.down_nodes.contains("gpu-a"));
}

#[test]
fn scheduler_node_up_emits_after_recovery() {
    let bus = Arc::new(EventBus::new());
    let cfg = Arc::new(std::sync::RwLock::new(Config {
        runtime: "static".to_string(),
        slots: vec![slot_cfg("s1", "gpu-a")],
        ..Default::default()
    }));
    let sched = Scheduler::new(cfg, Controller::Static);
    sched.attach_events(Arc::clone(&bus));
    busy_slot(&sched, 0);
    sched.mark_node_down("gpu-a");
    sched.mark_node_up("gpu-a");
    let all = bus.replay_since(0, &EventFilter::default());
    let types: Vec<&str> = all.iter().map(|e| e.event_type.as_str()).collect();
    assert!(types.contains(&NODE_DOWN));
    assert!(types.contains(&NODE_UP));
    let last_up = all
        .iter()
        .rev()
        .find(|e| e.event_type == NODE_UP)
        .expect("node.up");
    assert_eq!(last_up.node.as_deref(), Some("gpu-a"));
}

#[test]
fn scheduler_without_attached_bus_emits_nothing() {
    // A scheduler with no bus attached must not panic on node transitions;
    // emissions are silent no-ops until attach_events runs.
    let cfg = Arc::new(std::sync::RwLock::new(Config {
        runtime: "static".to_string(),
        slots: vec![slot_cfg("s1", "gpu-a")],
        ..Default::default()
    }));
    let sched = Scheduler::new(cfg, Controller::Static);
    busy_slot(&sched, 0);
    sched.mark_node_down("gpu-a");
    sched.mark_node_up("gpu-a");
    let st = sched.inner.state.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!st.down_nodes.contains("gpu-a"));
}

// ---------------------------------------------------------------------------
// CLI flag parsing (node, llm-use wait, llm-ask)
// ---------------------------------------------------------------------------

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn node_parse_args_reads_coordinator_event_url() {
    let args = node::parse_args(
        argv(&[
            "--port",
            "7901",
            "--node-id",
            "gpu-a",
            "--coordinator-event-url",
            "https://coord.example.test/events/intake",
        ])
        .into_iter(),
    )
    .expect("parse");
    assert_eq!(args.port, 7901);
    assert_eq!(args.node_id.as_deref(), Some("gpu-a"));
    assert_eq!(
        args.coordinator_event_url.as_deref(),
        Some("https://coord.example.test/events/intake")
    );
    // Inline =value form works too.
    let args = node::parse_args(argv(&["--coordinator-event-url=https://a.test/x"]).into_iter())
        .expect("parse");
    assert_eq!(
        args.coordinator_event_url.as_deref(),
        Some("https://a.test/x")
    );
    // Absent flag leaves it unset so config can supply it.
    let args = node::parse_args(argv(&["--node-id", "gpu-b"]).into_iter()).expect("parse");
    assert!(args.coordinator_event_url.is_none());
    // Unknown flags are rejected.
    assert!(node::parse_args(argv(&["--nope"]).into_iter()).is_err());
}

#[test]
fn node_parse_args_reads_allow_plaintext() {
    // Default: off, independently of the auth opt-out.
    let args = node::parse_args(argv(&["--node-id", "gpu-a"]).into_iter()).expect("parse");
    assert!(!args.allow_plaintext);
    assert!(!args.allow_insecure_lan);
    // The flag flips only allow_plaintext; request auth stays governed by
    // --allow-insecure-lan alone.
    let args = node::parse_args(argv(&["--allow-plaintext"]).into_iter()).expect("parse");
    assert!(args.allow_plaintext);
    assert!(!args.allow_insecure_lan);
    // The two flags combine without interfering.
    let args = node::parse_args(argv(&["--allow-plaintext", "--allow-insecure-lan"]).into_iter())
        .expect("parse");
    assert!(args.allow_plaintext);
    assert!(args.allow_insecure_lan);
}

#[test]
fn node_coordinator_url_plaintext_opt_in_wiring() {
    // The wiring used in run(): plaintext http on a non-loopback coordinator
    // URL is refused unless --allow-plaintext (or the auth opt-out) is set.
    let url = "http://192.0.2.50:18770/events/intake";
    let args =
        node::parse_args(argv(&["--coordinator-event-url", url]).into_iter()).expect("parse");
    let allow = args.allow_plaintext || args.allow_insecure_lan;
    assert!(node_transport::validate_node_transport_url(url, allow).is_err());
    let args =
        node::parse_args(argv(&["--coordinator-event-url", url, "--allow-plaintext"]).into_iter())
            .expect("parse");
    let allow = args.allow_plaintext || args.allow_insecure_lan;
    assert!(node_transport::validate_node_transport_url(url, allow).is_ok());
    // Loopback and https never need the opt-in.
    assert!(node_transport::validate_node_transport_url(
        "http://127.0.0.1:18770/events/intake",
        false
    )
    .is_ok());
    assert!(node_transport::validate_node_transport_url(
        "https://coord.example.test/events/intake",
        false
    )
    .is_ok());
}

#[test]
fn wait_parse_args_collects_every_flag() {
    let args = parse_wait_args(
        &argv(&[
            "--for",
            "slot.open",
            "--for",
            "task.completed",
            "--model",
            "m",
            "--slot",
            "s1",
            "--node",
            "gpu-a",
            "--task",
            "t9",
            "--timeout",
            "2.5",
            "--since",
            "4",
            "--on-event",
            "echo hi",
            "--no-immediate",
            "--stream",
            "--json",
        ]),
        Some("pre-set".to_string()),
    )
    .expect("parse");
    assert_eq!(args.types, vec!["slot.open", "task.completed"]);
    assert_eq!(args.model.as_deref(), Some("m"));
    assert_eq!(args.slot.as_deref(), Some("s1"));
    assert_eq!(args.node.as_deref(), Some("gpu-a"));
    assert_eq!(args.task.as_deref(), Some("t9"));
    assert_eq!(args.timeout, Some(2.5));
    assert_eq!(args.since, Some(4));
    assert_eq!(args.on_event.as_deref(), Some("echo hi"));
    assert!(!args.immediate);
    assert!(args.stream);
    assert!(args.json);
    // Defaults: immediate on, no timeout/since.
    let args = parse_wait_args(&argv(&["--for", "done"]), None).expect("parse");
    assert!(args.immediate);
    assert!(args.timeout.is_none());
    assert!(args.since.is_none());
    assert!(args.slot.is_none());
    // Bad numbers and unknown args fail.
    assert!(parse_wait_args(&argv(&["--since", "x"]), None).is_err());
    assert!(parse_wait_args(&argv(&["--bogus"]), None).is_err());
    assert!(parse_wait_args(&argv(&["--timeout"]), None).is_err());
}

#[test]
fn ask_parse_args_reads_event_flags() {
    let opts = parse_ask_args(&argv(&[
        "qwen4",
        "summarize this",
        "--notify-url",
        "https://coord.example.test/events/intake",
        "--on-done",
        "llm-use down",
        "--then",
        "reviewer",
        "tighten it",
        "--tag",
        "events",
        "--task",
        "t9",
        "--json",
    ]))
    .expect("parse");
    assert_eq!(opts.target, "qwen4");
    assert_eq!(opts.prompt.as_deref(), Some("summarize this"));
    assert_eq!(
        opts.notify_url.as_deref(),
        Some("https://coord.example.test/events/intake")
    );
    assert_eq!(opts.on_done.as_deref(), Some("llm-use down"));
    assert_eq!(
        opts.then_steps,
        vec![("reviewer".to_string(), "tighten it".to_string())]
    );
    assert_eq!(opts.tag.as_deref(), Some("events"));
    assert_eq!(opts.task.as_deref(), Some("t9"));
    assert!(opts.json_mode);
    // Event flags stay unset by default.
    let opts = parse_ask_args(&argv(&["qwen4", "hi"])).expect("parse");
    assert!(opts.notify_url.is_none());
    assert!(opts.on_done.is_none());
    assert!(opts.then_steps.is_empty());
    // Missing values and unknown options fail.
    assert!(parse_ask_args(&argv(&["qwen4", "--notify-url"])).is_err());
    assert!(parse_ask_args(&argv(&["qwen4", "--bogus"])).is_err());
}
