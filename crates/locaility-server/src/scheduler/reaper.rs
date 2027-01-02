// crates/locaility-server/src/scheduler/reaper.rs
//! Idle reaper: a background loop that unloads Ready slots idle for longer
//! than gateway.idle_timeout_s (0 disables) and sweeps expired or crashed
//! task holds every cycle. The scheduler's evictable rule protects in-flight
//! work and queued requests, so the reaper only ever frees slots nothing is
//! using. Unloading a slot never releases its task hold: the claim survives,
//! so the slot is not handed to another task while the owner may return.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::Config;
use crate::scheduler::Scheduler;
use crate::task_holds::TaskHolds;

#[cfg(test)]
pub fn spawn(
    cfg: Arc<RwLock<Config>>,
    scheduler: Scheduler,
    task_holds: TaskHolds,
) -> tokio::task::JoinHandle<()> {
    spawn_with_leases(
        cfg,
        scheduler,
        task_holds,
        Arc::new(crate::placement::PlacementLeaseTracker::new()),
    )
}

/// Spawn the reaper loop with temporary placement lease sweeping (issue #48)
/// and return its join handle; the caller aborts it on shutdown. The config
/// is re-read every cycle so /admin/reload changes take effect without a restart.
pub fn spawn_with_leases(
    cfg: Arc<RwLock<Config>>,
    scheduler: Scheduler,
    task_holds: TaskHolds,
    placement_leases: Arc<crate::placement::PlacementLeaseTracker>,
) -> tokio::task::JoinHandle<()> {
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
            // Sweep expired or crashed task holds and prune stale queue
            // tickets every cycle, independent of the idle-unload timeout.
            match task_holds.sweep().await {
                Ok(sweep) => {
                    for (task, slot) in &sweep.freed {
                        eprintln!(
                            "locaility-gateway: task hold '{task}' on '{slot}' expired; releasing"
                        );
                        scheduler.release_task_hold(task);
                    }
                    for task in &sweep.pruned {
                        eprintln!("locaility-gateway: pruned stale task queue ticket '{task}'");
                    }
                }
                Err(e) => eprintln!("locaility-gateway: task hold sweep failed: {e}"),
            }
            for (task_id, lease) in placement_leases.expired_leases(crate::placement::now_ms()) {
                eprintln!(
                    "locaility-gateway: placement lease for '{task_id}' on '{}' expired; releasing",
                    lease.slot
                );
                let _ = crate::admin_plan::release_one_lease(&scheduler, &lease).await;
            }
            // Cooperative idle micro-calibration (with accelerated quiet-hours cadence).
            let cfg_snap = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
            if cfg_snap.runtime != "static" && cfg_snap.router.auto_probe_idle {
                let (queued, running) = scheduler.queued_and_running();
                let holds_n = task_holds.list_holds().await.map_or(0, |v| v.len());
                let state_dir = cfg_snap
                    .source_path
                    .as_deref()
                    .and_then(std::path::Path::parent)
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(crate::resources::state_dir);
                let slot_rows = scheduler.snapshot_slots();
                if crate::bench::auto_probe::any_slot_transitioning(&slot_rows) {
                    if idle_timeout_s > 0 {
                        for name in scheduler.unload_idle_slots(idle_timeout_s).await {
                            eprintln!("locaility-gateway: idle reaper unloaded '{name}'");
                        }
                    }
                    continue;
                }
                let min_idle_s = slot_rows
                    .iter()
                    .filter_map(|s| s.get("idle_for_s").and_then(serde_json::Value::as_u64))
                    .min()
                    .unwrap_or(u64::MAX);
                let ups_ob = crate::energy::ups::latest_ups_snapshot().on_battery_active;
                let quiet_hours = crate::bench::auto_probe::is_quiet_hours_now(&state_dir);
                let (last_probe_s, _) = crate::bench::auto_probe::last_probe_state();
                let now_s = crate::bench::auto_probe::now_epoch_s();
                if let Ok(budget) = crate::bench::auto_probe::check_idle_probe_eligibility(
                    &cfg_snap,
                    running,
                    queued,
                    holds_n,
                    min_idle_s,
                    ups_ob,
                    quiet_hours,
                    now_s,
                    last_probe_s,
                    false,
                ) {
                    if crate::app_guard::assess_from_state(&state_dir).extra_vram_gib <= 0.0 {
                        let snaps = scheduler.slot_snapshots();
                        let _ = crate::bench::auto_probe::run_one_micro_probe(
                            &state_dir,
                            &cfg_snap,
                            &snaps,
                            budget,
                            quiet_hours,
                        )
                        .await;
                    }
                }
            }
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

    /// TaskHolds over a fresh temp database (the reaper sweeps holds every
    /// cycle, so the test needs a real one).
    fn temp_holds(name: &str) -> TaskHolds {
        let dir = crate::kit::test_env::unique_temp_dir(&format!("reaper-{name}"));
        let path = dir.join("holds.db");
        TaskHolds::new(&path, 3600, 60, 60, 60, 5).unwrap()
    }

    #[tokio::test]
    async fn spawn_loop_unloads_after_interval() {
        let cfg = static_config(1);
        let scheduler = Scheduler::new(cfg.clone(), Controller::Static);
        make_idle_slot(&scheduler, 5.0, 0);
        let handle = spawn(cfg, scheduler.clone(), temp_holds("spawn"));
        // The reaper checks every 1 s; after ~2.5 s the idle slot is gone.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        handle.abort();
        assert_eq!(slot_state(&scheduler), SlotState::Empty);
    }

    #[tokio::test]
    async fn spawn_loop_releases_expired_hold() {
        let cfg = static_config(0); // idle unloading off; sweep still runs.
        let scheduler = Scheduler::new(cfg.clone(), Controller::Static);
        let holds = temp_holds("sweep");
        // A hold on a dead local pid, last seen long ago: past crash grace.
        let dead = std::process::Command::new("true")
            .spawn()
            .map(|mut c| {
                let pid = c.id();
                let _ = c.wait();
                pid
            })
            .unwrap_or(u32::MAX);
        {
            let conn = holds.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO task_holds
                   (task_id, slot_name, model, owner_pid, owner_host,
                    steps_declared, steps_done, rounds, created_at, last_seen)
                 VALUES ('crashed', 'slot1', 'm1', ?1, '', NULL, 0, 0,
                         strftime('%s','now') - 3600, strftime('%s','now') - 3600)",
                rusqlite::params![dead as i64],
            )
            .unwrap();
        }
        scheduler.set_slot_held("slot1", "crashed");
        let handle = spawn(cfg, scheduler.clone(), holds);
        // The sweep runs each cycle (crash grace 60 s, hold last seen 1 h ago).
        tokio::time::sleep(Duration::from_millis(2500)).await;
        handle.abort();
        // The claim is released even though the slot itself was never unloaded.
        assert!(scheduler.inner.state.lock().unwrap().slots[0]
            .held_by
            .is_none());
    }
}
