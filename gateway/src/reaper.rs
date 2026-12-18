// gateway/src/reaper.rs
//! Idle reaper: a background loop that unloads Ready slots idle for longer
//! than gateway.idle_timeout_s (0 disables). The scheduler's evictable rule
//! protects in-flight work and queued requests, so the reaper only ever frees
//! slots nothing is using.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::Config;
use crate::scheduler::Scheduler;

/// Spawn the reaper loop and return its join handle; the caller aborts it on
/// shutdown. The config is re-read every cycle so /admin/reload changes take
/// effect without a restart.
pub fn spawn(cfg: Arc<RwLock<Config>>, scheduler: Scheduler) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let (idle_timeout_s, check_interval_s) = {
                let cfg = cfg.read().unwrap_or_else(|e| e.into_inner());
                (
                    cfg.gateway.idle_timeout_s,
                    cfg.gateway.idle_check_interval_s,
                )
            };
            let interval = Duration::from_secs(check_interval_s.clamp(1, 300));
            tokio::time::sleep(interval).await;
            if idle_timeout_s == 0 {
                continue;
            }
            for name in scheduler.unload_idle_slots(idle_timeout_s).await {
                eprintln!("locaility-gateway: idle reaper unloaded '{name}'");
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, GatewayConfig, ModelSpec, SlotConfig};
    use crate::controller::Controller;
    use crate::scheduler::{epoch_now, Scheduler, SlotState};

    /// A "static" runtime config with one 8 GiB slot and one 1 GiB model.
    fn static_config(idle_timeout_s: u64) -> Arc<RwLock<Config>> {
        let mut cfg = Config {
            runtime: "static".to_string(),
            ..Config::default()
        };
        cfg.gateway = GatewayConfig {
            idle_timeout_s,
            idle_check_interval_s: 1,
            ..GatewayConfig::default()
        };
        cfg.slots = vec![SlotConfig {
            name: "slot1".to_string(),
            role: "general".to_string(),
            memory_gib: 8.0,
            max_concurrency: 1,
            tensor_parallel_size: 1,
            ..SlotConfig::default()
        }];
        cfg.models.insert(
            "m1".to_string(),
            ModelSpec {
                url: Some("http://127.0.0.1:9".to_string()),
                memory_gib: 1.0,
                ..ModelSpec::default()
            },
        );
        Arc::new(RwLock::new(cfg))
    }

    /// Put slot1 in Ready state holding m1, last used `idle_ago_s` seconds
    /// ago (never used, so the load time is the idle clock).
    fn make_idle_slot(scheduler: &Scheduler, idle_ago_s: f64, in_flight: usize) {
        let mut st = scheduler
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = &mut st.slots[0];
        slot.model = Some("m1".to_string());
        slot.state = SlotState::Ready;
        slot.loaded_at = Some(epoch_now() - idle_ago_s);
        slot.in_flight = in_flight;
    }

    fn slot_state(scheduler: &Scheduler) -> SlotState {
        scheduler
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slots[0]
            .state
    }

    #[tokio::test]
    async fn unloads_ready_slot_idle_past_timeout() {
        let scheduler = Scheduler::new(static_config(1), Controller::Static);
        make_idle_slot(&scheduler, 5.0, 0);
        let unloaded = scheduler.unload_idle_slots(1).await;
        assert_eq!(unloaded, vec!["slot1".to_string()]);
        assert_eq!(slot_state(&scheduler), SlotState::Empty);
        let st = scheduler
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(st.slots[0].model.is_none());
    }

    #[tokio::test]
    async fn keeps_slot_when_not_yet_idle_enough() {
        let scheduler = Scheduler::new(static_config(10), Controller::Static);
        make_idle_slot(&scheduler, 5.0, 0);
        assert!(scheduler.unload_idle_slots(10).await.is_empty());
        assert_eq!(slot_state(&scheduler), SlotState::Ready);
    }

    #[tokio::test]
    async fn zero_timeout_disables_and_in_flight_is_never_unloaded() {
        // idle_timeout_s == 0: nothing is ever unloaded.
        let scheduler = Scheduler::new(static_config(0), Controller::Static);
        make_idle_slot(&scheduler, 3600.0, 0);
        assert!(scheduler.unload_idle_slots(0).await.is_empty());
        assert_eq!(slot_state(&scheduler), SlotState::Ready);

        // A slot with in-flight work is never unloaded, however idle.
        let scheduler = Scheduler::new(static_config(1), Controller::Static);
        make_idle_slot(&scheduler, 3600.0, 1);
        assert!(scheduler.unload_idle_slots(1).await.is_empty());
        assert_eq!(slot_state(&scheduler), SlotState::Ready);
    }

    #[tokio::test]
    async fn spawn_loop_unloads_after_interval() {
        let cfg = static_config(1);
        let scheduler = Scheduler::new(cfg.clone(), Controller::Static);
        make_idle_slot(&scheduler, 5.0, 0);
        let handle = spawn(cfg, scheduler.clone());
        // The reaper checks every 1 s; after ~2.5 s the idle slot is gone.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        handle.abort();
        assert_eq!(slot_state(&scheduler), SlotState::Empty);
    }
}
