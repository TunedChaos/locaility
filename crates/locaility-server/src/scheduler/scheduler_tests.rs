// crates/locaility-server/src/scheduler/scheduler_tests.rs
//! Unit tests for distributed replica dispatch, scale-out, and pin filtering.

use super::*;
use crate::config::SlotConfig;
use serde_json::{json, Value};

fn test_cfg(slots: Vec<SlotConfig>, models: BTreeMap<String, ModelSpec>) -> Arc<RwLock<Config>> {
    Arc::new(RwLock::new(Config {
        runtime: "static".to_string(),
        slots,
        models,
        ..Default::default()
    }))
}

fn slot_cfg(name: &str, node: Option<&str>, mem: f64, conc: usize) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        node: node.map(str::to_string),
        memory_gib: mem,
        max_concurrency: conc,
        ..Default::default()
    }
}

fn model_spec(mem: f64, pin: Option<Value>, max_replicas: usize) -> ModelSpec {
    ModelSpec {
        url: Some("http://127.0.0.1:19999".to_string()),
        memory_gib: mem,
        pin,
        max_replicas,
        ..Default::default()
    }
}

#[test]
fn dispatches_to_least_in_flight_replica() {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 2));
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("local"), 20.0, 2),
            slot_cfg("slot2", Some("worker-a"), 20.0, 2),
        ],
        models,
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        for s in &mut st.slots {
            s.state = SlotState::Ready;
            s.model = Some("m".to_string());
            s.base_url = Some("http://127.0.0.1:19999".to_string());
        }
        st.slots[0].in_flight = 1;
        st.slots[1].in_flight = 0;
        let d = try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            1,
            Instant::now(),
            None,
            &[],
            None,
        )
        .unwrap();
        assert_eq!(d.slot_name, "slot2");
    }
}

#[test]
fn scale_out_requires_saturation_and_empty_slot() {
    let mut models = BTreeMap::new();
    models.insert("a".to_string(), model_spec(10.0, None, 2));
    models.insert("b".to_string(), model_spec(10.0, None, 1));
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", None, 20.0, 1),
            slot_cfg("slot2", None, 20.0, 1),
        ],
        models,
    );
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let cfg_r = cfg.read().unwrap();
    let mut st = sched.inner.state.lock().unwrap();
    st.slots[0].state = SlotState::Ready;
    st.slots[0].model = Some("a".to_string());
    // Not saturated yet: no scale-out.
    assert!(try_place(
        &cfg_r,
        &sched.inner.node_caps,
        &sched.inner.lb,
        &mut st,
        "a",
        Instant::now(),
        None,
        &[]
    )
    .is_none());
    // Saturated + empty slot2: scales out into slot2.
    st.slots[0].in_flight = 1;
    let start = try_place(
        &cfg_r,
        &sched.inner.node_caps,
        &sched.inner.lb,
        &mut st,
        "a",
        Instant::now(),
        None,
        &[],
    )
    .unwrap();
    assert_eq!(start.slot_name, "slot2");
    // Model b has max_replicas=1 and never scales out even if saturated.
    st.slots[1].state = SlotState::Ready;
    st.slots[1].model = Some("b".to_string());
    st.slots[1].in_flight = 1;
    assert!(try_place(
        &cfg_r,
        &sched.inner.node_caps,
        &sched.inner.lb,
        &mut st,
        "b",
        Instant::now(),
        None,
        &[]
    )
    .is_none());
}

#[test]
fn pin_filters_by_slot_and_node() {
    let mut models = BTreeMap::new();
    models.insert(
        "pinned".to_string(),
        model_spec(10.0, Some(json!(["node:worker-a"])), 1),
    );
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("local"), 20.0, 1),
            slot_cfg("slot2", Some("worker-a"), 20.0, 1),
        ],
        models,
    );
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let cfg_r = cfg.read().unwrap();
    let mut st = sched.inner.state.lock().unwrap();
    let start = try_place(
        &cfg_r,
        &sched.inner.node_caps,
        &sched.inner.lb,
        &mut st,
        "pinned",
        Instant::now(),
        None,
        &[],
    )
    .unwrap();
    assert_eq!(start.slot_name, "slot2");
}

// -- persistent task holds ---------------------------------------------------

fn hold_cfg() -> Arc<RwLock<Config>> {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 1));
    test_cfg(vec![slot_cfg("slot1", None, 20.0, 1)], models)
}

#[test]
fn task_dispatch_claims_its_slot() {
    let cfg = hold_cfg();
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://127.0.0.1:19999".to_string());
        let d = try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            1,
            Instant::now(),
            Some("t1"),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(d.slot_name, "slot1");
        assert_eq!(st.slots[0].held_by.as_deref(), Some("t1"));
    }
    // A second task never dispatches into the claimed slot.
    {
        let mut st = sched.inner.state.lock().unwrap();
        assert!(try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            2,
            Instant::now(),
            Some("t2"),
            &[],
            None,
        )
        .is_none());
        assert!(try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            2,
            Instant::now(),
            None,
            &[],
            None,
        )
        .is_none());
    }
}

#[test]
fn held_slot_survives_unload_and_stays_reserved() {
    let cfg = hold_cfg();
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    sched.set_slot_held("slot1", "t1");
    // The reaper unloads the held slot: state goes Empty, the claim stays.
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Empty;
        st.slots[0].model = None;
    }
    assert!(sched.model_held_by_other("m", "t2"));
    assert!(!sched.model_held_by_other("m", "t1"));
    // Another task cannot place into it; the owning task can.
    {
        let cfg_r = cfg.read().unwrap();
        let mut st = sched.inner.state.lock().unwrap();
        assert!(try_place(
            &cfg_r,
            &sched.inner.node_caps,
            &sched.inner.lb,
            &mut st,
            "m",
            Instant::now(),
            Some("t2"),
            &[]
        )
        .is_none());
        let start = try_place(
            &cfg_r,
            &sched.inner.node_caps,
            &sched.inner.lb,
            &mut st,
            "m",
            Instant::now(),
            Some("t1"),
            &[],
        )
        .unwrap();
        assert_eq!(start.slot_name, "slot1");
    }
    // Releasing frees the slot for everyone. try_place reloaded the model into
    // slot1, so the freed tuple reports that model.
    let freed = sched.release_task_hold("t1");
    assert_eq!(freed, vec![("slot1".to_string(), Some("m".to_string()))]);
    assert!(!sched.model_held_by_other("m", "t2"));
    {
        // Drop the in-progress load so the slot is genuinely free for a fresh
        // (non-task) request; the claim is already gone, so this must place.
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Empty;
        st.slots[0].model = None;
    }
    {
        let cfg_r = cfg.read().unwrap();
        let mut st = sched.inner.state.lock().unwrap();
        let start = try_place(
            &cfg_r,
            &sched.inner.node_caps,
            &sched.inner.lb,
            &mut st,
            "m",
            Instant::now(),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(start.slot_name, "slot1");
    }
}

#[test]
fn running_counts_in_flight_queued_counts_waiting_only() {
    let cfg = hold_cfg();
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    {
        // One request executing in the single-concurrency slot.
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://127.0.0.1:19999".to_string());
        let d = try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            0,
            Instant::now(),
            None,
            &[],
            None,
        )
        .unwrap();
        assert_eq!(d.slot_name, "slot1");
    }
    assert_eq!(sched.queued_and_running(), (0, 1));
    assert_eq!(sched.total_queued(), 0);
    {
        // A second request waits for the busy slot: queued counts waiting
        // tickets only, so it never overlaps with the running count.
        let mut st = sched.inner.state.lock().unwrap();
        st.queues
            .entry("m".to_string())
            .or_default()
            .push_back(Ticket {
                id: 1,
                arrival: Instant::now(),
                error: None,
                request_id: None,
            });
    }
    assert_eq!(sched.queued_and_running(), (1, 1));
    assert_eq!(sched.total_queued(), 1);
    {
        // The first request finishes and the waiting one takes the slot.
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].in_flight = 0;
        *st.model_in_flight.get_mut("m").unwrap() -= 1;
        let d = try_dispatch(
            &mut st,
            &sched.inner.lb,
            "m",
            1,
            Instant::now(),
            None,
            &[],
            None,
        )
        .unwrap();
        assert_eq!(d.slot_name, "slot1");
        assert_eq!(st.queues.get("m").map_or(0, VecDeque::len), 0);
    }
    assert_eq!(sched.queued_and_running(), (0, 1));
    {
        // Both requests are done: nothing in flight, nothing waiting.
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].in_flight = 0;
        *st.model_in_flight.get_mut("m").unwrap() -= 1;
    }
    assert_eq!(sched.queued_and_running(), (0, 0));
    assert_eq!(sched.total_queued(), 0);
}

// -- multi-node queue attribution (issue #51) --------------------------------

#[test]
fn snapshot_queue_reports_serving_and_eligible_nodes() {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 1));
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("worker-a"), 20.0, 1),
            slot_cfg("slot2", Some("worker-b"), 20.0, 1),
            slot_cfg("slot3", Some("worker-c"), 20.0, 1),
            slot_cfg("slot4", None, 5.0, 1), // too small for m, never eligible
        ],
        models,
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        // slot1 ready with m, slot2 loading m; slot3 fits but is empty.
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[1].state = SlotState::Loading;
        st.slots[1].model = Some("m".to_string());
    }
    let snap = sched.snapshot_queue();
    let m = &snap["models"]["m"];
    // Serving now: worker-a (ready) and worker-b (loading), sorted and unique.
    assert_eq!(m["nodes"], json!(["worker-a", "worker-b"]));
    // Eligible: any node with a fitting slot, including the idle worker-c.
    assert_eq!(
        m["eligible_nodes"],
        json!(["worker-a", "worker-b", "worker-c"])
    );
}

#[test]
fn snapshot_queue_normalizes_empty_node_to_local() {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 1));
    let cfg = test_cfg(vec![slot_cfg("slot1", None, 20.0, 1)], models);
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].node = String::new(); // force an empty node label
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
    }
    let snap = sched.snapshot_queue();
    assert_eq!(snap["models"]["m"]["nodes"], json!(["local"]));
    assert_eq!(snap["models"]["m"]["eligible_nodes"], json!(["local"]));
    // slot_node normalizes an empty node and reports "local" for unknown slots.
    assert_eq!(sched.slot_node("slot1"), "local");
    assert_eq!(sched.slot_node("nosuch"), "local");
}

#[test]
fn attribute_holds_to_nodes_labels_each_hold_slot() {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 1));
    let cfg = test_cfg(vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)], models);
    let sched = Scheduler::new(cfg, Controller::Static);
    let holds = vec![
        json!({"task": "t1", "slot": "slot1"}),
        json!({"task": "t2", "slot": "unknown"}),
    ];
    let out = attribute_holds_to_nodes(&sched, holds);
    assert_eq!(out[0]["node"], json!("worker-a"));
    assert_eq!(out[1]["node"], json!("local"));
    // The original hold fields are preserved.
    assert_eq!(out[0]["task"], json!("t1"));
    assert_eq!(out[1]["slot"], json!("unknown"));
}

#[test]
fn restore_holds_reapplies_claims_after_restart() {
    let cfg = hold_cfg();
    let sched = Scheduler::new(cfg, Controller::Static);
    sched.restore_holds(&[("t1".to_string(), "slot1".to_string())]);
    {
        let st = sched.inner.state.lock().unwrap();
        assert_eq!(st.slots[0].held_by.as_deref(), Some("t1"));
        assert!(st.slots[0].entry().get("held_by").is_some());
    }
    // Restoring never steals a slot claimed by a different task. Free the
    // t1 claim first, give the slot to t2, then restore t1: t2 must win.
    sched.release_task_hold("t1");
    sched.set_slot_held("slot1", "t2");
    sched.restore_holds(&[("t1".to_string(), "slot1".to_string())]);
    let st = sched.inner.state.lock().unwrap();
    assert_eq!(st.slots[0].held_by.as_deref(), Some("t2"));
}

#[test]
fn claim_idle_slots_holds_local_only_and_rejects_busy_or_other_task() {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 1));
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", None, 20.0, 1),
            slot_cfg("worker-gpu", Some("worker-a"), 8.0, 1),
        ],
        models,
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    let claimed = sched.claim_idle_slots("bench-1", None, true).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].0, "slot1");
    // A second task cannot steal the held slot.
    assert!(sched.claim_idle_slots("other", None, true).is_err());
    // Explicit remote slot is rejected when local_only=true.
    let remote = vec!["worker-gpu".to_string()];
    assert!(sched
        .claim_idle_slots("bench-1", Some(&remote), true)
        .is_err());
    // Releasing frees slot1 for another task.
    sched.release_task_hold("bench-1");
    let claimed2 = sched.claim_idle_slots("other", None, true).unwrap();
    assert_eq!(claimed2[0].0, "slot1");
}

#[test]
fn snapshot_slots_queue_and_holds_expose_execution_modes_runtime_and_urgency() {
    let mut gpu = slot_cfg("local-gpu", Some("local"), 24.0, 1);
    gpu.device = Some("gpu".to_string());
    let mut cpu = slot_cfg("worker-cpu", Some("worker-a"), 32.0, 1);
    cpu.device = Some("cpu".to_string());

    let mut moe = model_spec(16.0, None, 2);
    moe.execution_mode = crate::config::ExecutionMode::Hybrid;
    moe.runtime = Some("ktransformers".to_string());

    let mut models = BTreeMap::new();
    models.insert("moe".to_string(), moe);

    let mut pools = BTreeMap::new();
    pools.insert(
        "pool:fast".to_string(),
        crate::pools::PoolConfig {
            models: vec!["moe".to_string()],
            ..Default::default()
        },
    );

    let mut cfg = Config {
        runtime: "llamacpp".to_string(),
        slots: vec![gpu, cpu],
        models,
        pools,
        ..Default::default()
    };
    cfg.router.default_urgency = crate::config::RequestUrgency::Background;

    let sched = Scheduler::new(Arc::new(RwLock::new(cfg)), Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("moe".to_string());
    }

    let slots = sched.snapshot_slots();
    assert_eq!(slots[0]["execution_mode"], json!("hybrid"));
    assert_eq!(slots[0]["runtime"], json!("ktransformers"));
    assert_eq!(slots[1]["execution_mode"], json!("cpu"));

    let q = sched.snapshot_queue();
    assert_eq!(q["models"]["moe"]["execution_modes"], json!(["hybrid"]));
    assert_eq!(q["models"]["moe"]["eligible_modes"], json!(["hybrid"]));
    assert_eq!(q["models"]["moe"]["runtime"], json!("ktransformers"));
    assert_eq!(
        q["pools"]["pool:fast"]["members"][0]["execution_mode"],
        json!("hybrid")
    );
    assert_eq!(
        q["pools"]["pool:fast"]["members"][0]["runtime"],
        json!("ktransformers")
    );
    assert_eq!(q["load_balancing"]["default_urgency"], json!("background"));
    assert_eq!(q["load_balancing"]["cost_profile"], json!("balanced"));

    let holds = attribute_holds_to_nodes(
        &sched,
        vec![json!({"task": "t1", "slot": "local-gpu", "model": "moe"})],
    );
    assert_eq!(holds[0]["execution_mode"], json!("hybrid"));
    assert_eq!(holds[0]["runtime"], json!("ktransformers"));
}
