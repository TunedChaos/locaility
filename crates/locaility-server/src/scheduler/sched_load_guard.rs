// crates/locaility-server/src/scheduler/sched_load_guard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! RAII `SlotLoadingGuard` and disconnected-waiter checks for `sched_admin::run_load`,
//! ensuring panicked, aborted, or abandoned loads never wedge a slot in `SlotState::Loading`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::ModelSpec;
use crate::controller::LoadOutcome;
use crate::error::GatewayError;
use crate::runtime::LoadError;
use crate::scheduler::{Inner, SlotState};

pub(crate) struct SlotLoadingGuard {
    inner: Arc<Inner>,
    slot_idx: usize,
    armed: bool,
}

impl SlotLoadingGuard {
    pub(crate) fn new(inner: Arc<Inner>, slot_idx: usize) -> Self {
        Self {
            inner,
            slot_idx,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SlotLoadingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut emptied = false;
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = st.slots.get_mut(self.slot_idx) {
                if slot.state == SlotState::Loading {
                    slot.model = None;
                    slot.base_url = None;
                    slot.api_model = None;
                    slot.shard_plan = None;
                    slot.loaded_at = None;
                    slot.state = SlotState::Empty;
                    emptied = true;
                }
            }
            if emptied {
                crate::events_sched::emit_slot_open(&self.inner, &st, &st.slots[self.slot_idx]);
            }
        }
        if emptied {
            self.inner.notify.notify_waiters();
        }
    }
}

/// True when an explicit admin load is running OR at least one queued request ticket
/// is still waiting for `model`.
pub(crate) fn has_active_waiters_or_admin(inner: &Inner, model: &str, is_admin: bool) -> bool {
    if is_admin {
        return true;
    }
    let st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    st.queues.get(model).is_some_and(|q| !q.is_empty())
}

async fn wait_until_waiters_vanish(inner: &Inner, model: &str) {
    loop {
        if !has_active_waiters_or_admin(inner, model, false) {
            return;
        }
        tokio::select! {
            _ = inner.notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}

pub(crate) enum WatchedLoadOutcome {
    Loaded(Result<LoadOutcome, LoadError>),
    WaitersDisconnected,
}

pub(crate) fn classify_load_failure(
    inner: &Inner,
    failed_node: &str,
    is_sharded: bool,
    model: &str,
    err: Option<LoadError>,
) -> (bool, Value, GatewayError) {
    match err {
        Some(LoadError::HardwareCapacity(ref cap)) => {
            if !is_sharded {
                inner.node_caps.record_capacity_failure(failed_node, cap);
            }
            (
                true,
                json!({
                    "error": cap.message.clone(),
                    "code": "hardware_capacity_exceeded",
                    "node": failed_node,
                    "capacity": cap,
                }),
                GatewayError::hardware_capacity(cap),
            )
        }
        Some(LoadError::Other(ref msg)) => (
            false,
            json!({ "error": msg.clone() }),
            GatewayError::backend_error(format!("backend failed to load model '{model}': {msg}")),
        ),
        None => (
            false,
            json!({ "error": "unknown error" }),
            GatewayError::backend_error(format!(
                "backend failed to load model '{model}': unknown error"
            )),
        ),
    }
}

/// Execute `controller.load` while watching for non-admin client disconnects so an
/// abandoned demand-load cleans up its backend and releases `SlotState::Loading`.
pub(crate) async fn load_with_disconnect_watch(
    inner: &Inner,
    model: &str,
    spec: &ModelSpec,
    slot_name: &str,
    is_admin: bool,
) -> WatchedLoadOutcome {
    if !has_active_waiters_or_admin(inner, model, is_admin) {
        return WatchedLoadOutcome::WaitersDisconnected;
    }
    if is_admin {
        return WatchedLoadOutcome::Loaded(inner.controller.load(model, spec, slot_name).await);
    }
    tokio::select! {
        res = inner.controller.load(model, spec, slot_name) => WatchedLoadOutcome::Loaded(res),
        () = wait_until_waiters_vanish(inner, model) => {
            inner.controller.unload_or_reap(Some(model), slot_name).await;
            WatchedLoadOutcome::WaitersDisconnected
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock};
    use std::time::Duration;

    use crate::config::{Config, ModelSpec, SlotConfig};
    use crate::controller::Controller;
    use crate::scheduler::{Scheduler, SlotState};

    fn test_scheduler_with_model(model_name: &str) -> (Scheduler, ModelSpec) {
        let spec = ModelSpec {
            url: Some("http://127.0.0.1:19998".to_string()),
            memory_gib: 8.0,
            ..ModelSpec::default()
        };
        let mut models = BTreeMap::new();
        models.insert(model_name.to_string(), spec.clone());
        let cfg = Config {
            runtime: "static".to_string(),
            slots: vec![SlotConfig {
                name: "local-cpu".to_string(),
                device: Some("cpu".to_string()),
                memory_gib: 16.0,
                ..SlotConfig::default()
            }],
            models,
            ..Config::default()
        };
        let sched = Scheduler::new(Arc::new(RwLock::new(cfg)), Controller::Static);
        (sched, spec)
    }

    #[tokio::test]
    async fn aborted_load_task_resets_loading_slot_to_empty_and_notifies_waiters() {
        let (sched, _spec) = test_scheduler_with_model("aborted-model");
        {
            let mut st = sched.inner.state.lock().unwrap();
            st.slots[0].state = SlotState::Loading;
            st.slots[0].model = Some("aborted-model".to_string());
        }
        let inner = Arc::clone(&sched.inner);
        let waiter = sched.inner.notify.notified();
        let handle = tokio::spawn(async move {
            let _guard = super::SlotLoadingGuard::new(inner, 0);
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;

        tokio::time::timeout(Duration::from_millis(250), waiter)
            .await
            .expect("aborting a guarded load must notify scheduler waiters");
        let st = sched.inner.state.lock().unwrap();
        assert_eq!(st.slots[0].state, SlotState::Empty);
        assert_eq!(st.slots[0].model, None);
    }

    #[tokio::test]
    async fn non_admin_load_aborts_cleanly_when_all_queued_waiters_disconnect() {
        let (sched, spec) = test_scheduler_with_model("abandoned-model");
        {
            let mut st = sched.inner.state.lock().unwrap();
            st.slots[0].state = SlotState::Loading;
            st.slots[0].model = Some("abandoned-model".to_string());
        }
        crate::sched_admin::run_load_with_origin(
            Arc::clone(&sched.inner),
            0,
            "abandoned-model".to_string(),
            spec.clone(),
            None,
            "local-cpu".to_string(),
            false,
        )
        .await;

        {
            let st = sched.inner.state.lock().unwrap();
            assert_eq!(
                st.slots[0].state,
                SlotState::Empty,
                "demand load with zero remaining waiters must release slot back to Empty"
            );
            assert_eq!(st.slots[0].model, None);
        }

        {
            let mut st = sched.inner.state.lock().unwrap();
            st.slots[0].state = SlotState::Loading;
            st.slots[0].model = Some("abandoned-model".to_string());
        }
        crate::sched_admin::run_load_with_origin(
            Arc::clone(&sched.inner),
            0,
            "abandoned-model".to_string(),
            spec,
            None,
            "local-cpu".to_string(),
            true,
        )
        .await;
        let st = sched.inner.state.lock().unwrap();
        assert_eq!(st.slots[0].state, SlotState::Ready);
        assert_eq!(st.slots[0].model.as_deref(), Some("abandoned-model"));
    }
}
