// gateway/src/scheduler_tests.rs
//! Unit tests for distributed replica dispatch, scale-out, and pin filtering.

use super::*;
use crate::config::SlotConfig;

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
        let d = try_dispatch(&mut st, "m", 1, Instant::now()).unwrap();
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
    assert!(try_place(&cfg_r, &mut st, "a", Instant::now()).is_none());
    // Saturated + empty slot2: scales out into slot2.
    st.slots[0].in_flight = 1;
    let start = try_place(&cfg_r, &mut st, "a", Instant::now()).unwrap();
    assert_eq!(start.slot_name, "slot2");
    // Model b has max_replicas=1 and never scales out even if saturated.
    st.slots[1].state = SlotState::Ready;
    st.slots[1].model = Some("b".to_string());
    st.slots[1].in_flight = 1;
    assert!(try_place(&cfg_r, &mut st, "b", Instant::now()).is_none());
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
    let start = try_place(&cfg_r, &mut st, "pinned", Instant::now()).unwrap();
    assert_eq!(start.slot_name, "slot2");
}
