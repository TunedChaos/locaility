// crates/locaility-server/src/scheduler/reserve_gate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! FIFO gate in front of the resource-reserve check (issue #10).
//!
//! When a load would break the resource reserve the gateway used to refuse it
//! immediately. Now the load queues behind a FIFO ticket list: only the head
//! ticket re-runs the reserve check about once per second until it fits, so
//! loads proceed in arrival order and no waiter jumps the queue. The wait is
//! bounded by `resources.load_queue_timeout_s` from the state config (default:
//! the gateway `queue_timeout_s`, 600 s); `0` restores the old behavior of
//! refusing immediately. Requests that go through the gateway scheduler keep
//! their own `queue_timeout_s` deadline, so the earliest deadline wins.
//!
//! Issue #27: the queue is split per device. A CPU load runs only the RAM
//! reserve check and queues in its own FIFO lane, so it never waits behind GPU
//! VRAM waiters (and vice versa). `waiting()` merges both lanes ordered by
//! arrival so the admin queue snapshot stays a single list.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::resources::{self, ResourceNeed};

/// How often the head ticket re-runs the reserve check.
const POLL: Duration = Duration::from_secs(1);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One waiter in the reserve queue.
struct Entry {
    id: u64,
    model: String,
    since: Instant,
    reason: Option<String>,
}

/// Map a device name to its queue index: 0 = GPU/Hybrid, 1 = CPU, 2 = NVMe.
fn device_idx(device: &str) -> usize {
    if device.eq_ignore_ascii_case("cpu") {
        1
    } else if device.eq_ignore_ascii_case("nvme") {
        2
    } else {
        0
    }
}

/// RAII guard that removes a waiter from the FIFO queue if the future is
/// cancelled/dropped (for example when a scheduler deadline fires).
struct QueueGuard<'a> {
    gate: &'a ReserveGate,
    id: u64,
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        for q in &self.gate.queues {
            let mut q = q.lock().unwrap_or_else(|e| e.into_inner());
            q.retain(|e| e.id != self.id);
        }
    }
}

/// The FIFO reserve queue, one lane per device (issue #27): index 0 is GPU,
/// index 1 is CPU. Each lane is an independent FIFO, so a CPU load never waits
/// behind GPU VRAM waiters. One process-wide instance serves the gateway
/// scheduler, admin loads and the CLI paths; tests build their own.
/// Per-drive active stream counter (`slot_key -> drive_id`) enforcing 1 active
/// NVMe stream per physical drive (`max_concurrent_streams`) while allowing
/// GPU, CPU, and separate NVMe drives to run simultaneously.
#[derive(Default)]
pub struct ReserveGate {
    queues: [Mutex<VecDeque<Entry>>; 3],
    drive_holders: Mutex<BTreeMap<String, String>>,
}

impl ReserveGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wait for the resource reserve in FIFO order with an explicit re-check interval (tests use a
    /// short one so they do not wait a full second per attempt). `device` picks
    /// the FIFO lane ("cpu" or anything else, which is treated as GPU).
    /// Issue #60: the check reports [`resources::LoadCheckError`]; a
    /// HardwareCapacity result removes the ticket immediately and fails fast
    /// (no queueing, no sleeping), while TransientContention keeps the FIFO
    /// wait until the deadline.
    pub async fn acquire_with(
        &self,
        model: &str,
        timeout_s: f64,
        poll: Duration,
        device: &str,
        check: impl Fn() -> Result<(), resources::LoadCheckError>,
    ) -> Result<(), resources::LoadCheckError> {
        if !timeout_s.is_finite() || timeout_s <= 0.0 {
            return check();
        }
        let idx = device_idx(device);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let position = {
            let mut q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
            let pos = q.len();
            q.push_back(Entry {
                id,
                model: model.to_string(),
                since: Instant::now(),
                reason: None,
            });
            pos
        };
        let _guard = QueueGuard { gate: self, id };
        let mut logged_queue = position > 0;
        if logged_queue {
            eprintln!(
                "locaility-gateway: model '{model}' queued for the resource reserve (position {})",
                position + 1
            );
        }
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        loop {
            // Only the head ticket attempts the check: strict FIFO, no
            // starving and no jumping the queue. The lock is released across
            // the check, which is safe because the head stays queued while it
            // runs, so no other ticket can become the head meanwhile.
            let is_head = {
                let q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
                q.front().is_some_and(|e| e.id == id)
            };
            if is_head {
                match check() {
                    Ok(()) => {
                        let waited = {
                            let mut q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
                            let since = q.iter().find(|e| e.id == id).map(|e| e.since);
                            q.retain(|e| e.id != id);
                            since.map(|s| s.elapsed())
                        };
                        if logged_queue {
                            if let Some(w) = waited {
                                eprintln!(
                                    "locaility-gateway: model '{model}' started after {:.0}s waiting for the resource reserve",
                                    w.as_secs_f64()
                                );
                            }
                        }
                        return Ok(());
                    }
                    Err(resources::LoadCheckError::HardwareCapacity(cap)) => {
                        // Issue #60: the load can never fit this machine;
                        // drop the ticket now instead of sleeping to the
                        // deadline (the QueueGuard also removes it on drop).
                        {
                            let mut q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
                            q.retain(|e| e.id != id);
                        }
                        eprintln!(
                            "locaility-gateway: model '{model}' refused before queueing: {}",
                            cap.message
                        );
                        return Err(resources::LoadCheckError::HardwareCapacity(cap));
                    }
                    Err(resources::LoadCheckError::TransientContention(reason)) => {
                        if !logged_queue {
                            eprintln!(
                                "locaility-gateway: model '{model}' queued for the resource reserve ({reason})"
                            );
                            logged_queue = true;
                        }
                        let mut q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(e) = q.iter_mut().find(|e| e.id == id) {
                            e.reason = Some(reason);
                        }
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let (waited, reason) = {
                    let mut q = self.queues[idx].lock().unwrap_or_else(|e| e.into_inner());
                    let entry = q.iter_mut().find(|e| e.id == id);
                    match entry {
                        Some(e) => {
                            let waited = e.since.elapsed();
                            let reason = e.reason.clone();
                            q.retain(|e2| e2.id != id);
                            (waited, reason)
                        }
                        None => (Duration::ZERO, None),
                    }
                };
                let last = reason.as_deref().unwrap_or("no check attempted yet");
                let msg = format!(
                    "resource reserve: '{model}' waited {:.0}s for the reserve and timed out (last: {last})",
                    waited.as_secs_f64()
                );
                eprintln!("locaility-gateway: {msg}");
                return Err(resources::LoadCheckError::TransientContention(msg));
            }
            tokio::time::sleep(poll.min(remaining)).await;
        }
    }

    /// Loads currently waiting for the resource reserve, merged across all
    /// device lanes and ordered by arrival time (issue #27).
    pub fn waiting(&self) -> Vec<Value> {
        const LANE_NAMES: [&str; 3] = ["gpu", "cpu", "nvme"];
        let mut entries: Vec<(Instant, String, Option<String>, &'static str)> = Vec::new();
        for (idx, q) in self.queues.iter().enumerate() {
            let lane = LANE_NAMES.get(idx).copied().unwrap_or("gpu");
            let q = q.lock().unwrap_or_else(|e| e.into_inner());
            for e in q.iter() {
                entries.push((e.since, e.model.clone(), e.reason.clone(), lane));
            }
        }
        entries.sort_by_key(|(since, _, _, _)| *since);
        entries
            .iter()
            .map(|(since, model, reason, lane)| {
                json!({
                    "model": model,
                    "device": lane,
                    "execution_mode": lane,
                    "waited_s": (since.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                    "reason": reason,
                })
            })
            .collect()
    }
    /// Claim or check a per-drive NVMe I/O stream lease for `slot_key`.
    pub fn check_or_claim_drive_slot(
        &self,
        slot_key: &str,
        drive_id: &str,
        max_streams: usize,
    ) -> Result<(), resources::LoadCheckError> {
        let cap = max_streams.max(1);
        let mut holders = self.drive_holders.lock().unwrap_or_else(|e| e.into_inner());
        let active_others = holders
            .iter()
            .filter(|(k, d)| k.as_str() != slot_key && d.as_str() == drive_id)
            .count();
        if active_others >= cap {
            return Err(resources::LoadCheckError::TransientContention(format!(
                "nvme I/O lane '{drive_id}' busy ({active_others}/{cap} active drive-streamers)"
            )));
        }
        holders.insert(slot_key.to_string(), drive_id.to_string());
        Ok(())
    }

    /// Release a slot's per-drive NVMe I/O stream lease on unload or shutdown.
    pub fn release_drive_slot(&self, slot_key: &str) {
        let mut holders = self.drive_holders.lock().unwrap_or_else(|e| e.into_inner());
        holders.remove(slot_key);
    }

    /// Snapshot active per-drive NVMe leases (`slot -> drive_id`).
    pub fn active_drive_leases(&self) -> BTreeMap<String, String> {
        self.drive_holders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

static GATE: OnceLock<ReserveGate> = OnceLock::new();

fn global() -> &'static ReserveGate {
    GATE.get_or_init(ReserveGate::new)
}

/// Release any active per-drive NVMe lease held by `slot_key`.
pub fn release_drive_slot(slot_key: &str) {
    global().release_drive_slot(slot_key);
}

/// Active per-drive NVMe leases (`slot -> drive_id`).
pub fn active_drive_leases() -> BTreeMap<String, String> {
    global().active_drive_leases()
}

/// Wait for split 4-tier resource reserves (VRAM, RAM, and optional per-drive NVMe I/O lane).
pub async fn acquire_for_need(
    state_dir: &std::path::Path,
    model: &str,
    slot_key: &str,
    need: &ResourceNeed,
    default_timeout_s: f64,
) -> Result<(), resources::LoadCheckError> {
    resources::check_split_physical_capacity(state_dir, need)
        .map_err(resources::LoadCheckError::HardwareCapacity)?;
    let device = need.device.as_str();
    acquire_with_check(state_dir, model, default_timeout_s, POLL, device, || {
        resources::check_split_load_classified(state_dir, need)?;
        if let Some(ref drive_id) = need.drive_id {
            global().check_or_claim_drive_slot(slot_key, drive_id, need.max_drive_streams)?;
        }
        Ok(())
    })
    .await
}

/// Wait for the resource reserve before loading a model of `need_gib`, then
/// return `Ok(())`. The timeout comes from `resources.load_queue_timeout_s`
/// in `<state_dir>/config.json`; `default_timeout_s` (the gateway
/// `queue_timeout_s`) applies when the key is unset. Device-aware (issue
/// #27): `device` selects the FIFO reserve lane and the reserve check;
/// "cpu" runs only the RAM check and queues in its own lane. Issue #60: a
/// load that can never fit fails fast with
/// [`resources::LoadCheckError::HardwareCapacity`] before it ever queues.
pub async fn acquire_for(
    state_dir: &std::path::Path,
    model: &str,
    need_gib: Option<f64>,
    default_timeout_s: f64,
    device: &str,
) -> Result<(), resources::LoadCheckError> {
    resources::check_physical_capacity(state_dir, need_gib, device)
        .map_err(resources::LoadCheckError::HardwareCapacity)?;
    acquire_with_check(state_dir, model, default_timeout_s, POLL, device, || {
        resources::check_load_classified(state_dir, need_gib, device)
    })
    .await
}

async fn acquire_with_check(
    state_dir: &std::path::Path,
    model: &str,
    default_timeout_s: f64,
    poll: Duration,
    device: &str,
    check: impl Fn() -> Result<(), resources::LoadCheckError>,
) -> Result<(), resources::LoadCheckError> {
    let timeout = resources::load_queue_timeout_s(state_dir).unwrap_or(default_timeout_s);
    global()
        .acquire_with(model, timeout, poll, device, check)
        .await
}

/// Loads currently waiting for the resource reserve (GET /admin/queue and the
/// WebSocket snapshot show them as `reserve_waiting`).
pub fn waiting() -> Vec<Value> {
    global().waiting()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    const FAST: Duration = Duration::from_millis(20);

    /// Issue #60: a simulated transient-contention failure for gate checks.
    fn simulated() -> resources::LoadCheckError {
        resources::LoadCheckError::TransientContention("resource reserve: simulated".to_string())
    }

    /// Issue #60: a simulated permanent capacity failure for gate checks.
    fn capacity() -> resources::LoadCheckError {
        resources::LoadCheckError::HardwareCapacity(resources::HardwareCapacityError {
            need_gib: 64.0,
            live_total_gib: 16.0,
            reserve_gib: 2.4,
            device: "gpu".to_string(),
            message: "resource reserve: loading needs about 64.0 GiB RAM, 2.0 GiB free, reserve 2.4 GiB (resources preset shared)".to_string(),
        })
    }

    #[tokio::test]
    async fn refused_load_waits_then_starts() {
        let gate = ReserveGate::new();
        let attempts = AtomicU64::new(0);
        let started = Instant::now();
        let out = gate
            .acquire_with("m", 10.0, FAST, "gpu", || {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Err(simulated())
                } else {
                    Ok(())
                }
            })
            .await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert!(started.elapsed() >= FAST);
        assert!(gate.waiting().is_empty());
    }

    #[tokio::test]
    async fn fifo_order_head_blocks_later_waiters() {
        let gate = Arc::new(ReserveGate::new());
        let release = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::<String>::new()));

        let rel = Arc::clone(&release);
        let ord = Arc::clone(&order);
        let g = Arc::clone(&gate);
        let a = tokio::spawn(async move {
            g.acquire_with("a", 30.0, FAST, "gpu", || {
                ord.lock().unwrap().push("a".to_string());
                if rel.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(simulated())
                }
            })
            .await
        });
        // Let A become the head and record a few failed checks.
        tokio::time::sleep(FAST * 3).await;
        let g = Arc::clone(&gate);
        let ord = Arc::clone(&order);
        let b = tokio::spawn(async move {
            g.acquire_with("b", 30.0, FAST, "gpu", || {
                ord.lock().unwrap().push("b".to_string());
                Ok(())
            })
            .await
        });
        // B is queued behind A: its check must not run while A holds the head.
        tokio::time::sleep(FAST * 4).await;
        {
            let ord = order.lock().unwrap();
            assert!(
                !ord.contains(&"b".to_string()),
                "B jumped the queue: {ord:?}"
            );
        }
        release.store(true, Ordering::SeqCst);
        assert!(a.await.unwrap().is_ok());
        assert!(b.await.unwrap().is_ok());
        let ord = order.lock().unwrap();
        let last_a = ord.iter().rposition(|m| m == "a").unwrap();
        let first_b = ord.iter().position(|m| m == "b").unwrap();
        assert!(
            last_a < first_b,
            "A must leave before B is attempted: {ord:?}"
        );
    }

    #[tokio::test]
    async fn timeout_reports_wait_and_last_reason() {
        let gate = ReserveGate::new();
        let out = gate
            .acquire_with("m", 0.1, FAST, "gpu", || {
                Err(resources::LoadCheckError::TransientContention(
                    "resource reserve: loading needs about 40.0 GiB RAM".to_string(),
                ))
            })
            .await;
        let err = out.unwrap_err().to_string();
        assert!(err.contains("waited"), "{err}");
        assert!(err.contains("timed out"), "{err}");
        assert!(err.contains("40.0 GiB RAM"), "{err}");
        assert!(gate.waiting().is_empty());
    }

    #[tokio::test]
    async fn timeout_zero_refuses_immediately() {
        let gate = ReserveGate::new();
        let attempts = AtomicU64::new(0);
        let out = gate
            .acquire_with("m", 0.0, FAST, "gpu", || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(simulated())
            })
            .await;
        match out {
            Err(resources::LoadCheckError::TransientContention(msg)) => {
                assert_eq!(
                    msg, "resource reserve: simulated",
                    "timeout 0 keeps the old refuse-immediately behavior"
                );
            }
            other => panic!("expected transient contention, got {other:?}"),
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(gate.waiting().is_empty());
    }

    #[tokio::test]
    async fn acquire_reads_timeout_from_state_config() {
        // Deterministic on every OS (no /proc/meminfo or real GPU required):
        // the gate must bound the wait by resources.load_queue_timeout_s from
        // <state_dir>/config.json, not by the caller default (600 s), and
        // report the last reserve reason.
        let dir = crate::kit::test_env::unique_temp_dir("locaility-gate-timeout-test");
        std::fs::write(
            dir.join("config.json"),
            r#"{"resources": {"load_queue_timeout_s": 0.1}}"#,
        )
        .unwrap();
        let out =
            super::acquire_with_check(&dir, "huge-model", 600.0, FAST, "gpu", || Err(simulated()))
                .await;
        let err = out.unwrap_err().to_string();
        assert!(err.contains("huge-model"), "{err}");
        assert!(err.contains("timed out"), "{err}");
        assert!(err.contains("resource reserve"), "{err}");
        assert!(super::waiting().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn waiting_snapshot_shows_model_wait_and_reason() {
        let gate = Arc::new(ReserveGate::new());
        let release = Arc::new(AtomicBool::new(false));
        let rel = Arc::clone(&release);
        let g = Arc::clone(&gate);
        let task = tokio::spawn(async move {
            g.acquire_with("big-model", 30.0, FAST, "gpu", || {
                if rel.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(simulated())
                }
            })
            .await
        });
        // Wait for the first failed check so the entry carries a reason.
        let snapshot = loop {
            tokio::time::sleep(FAST).await;
            let w = gate.waiting();
            if !w.is_empty() && w[0].get("reason").is_some() {
                break w;
            }
        };
        assert_eq!(snapshot[0]["model"], "big-model");
        assert!(snapshot[0]["waited_s"].as_f64().unwrap_or(0.0) >= 0.0);
        assert!(snapshot[0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("resource reserve"));
        release.store(true, Ordering::SeqCst);
        assert!(task.await.unwrap().is_ok());
        assert!(gate.waiting().is_empty());
    }

    #[tokio::test]
    async fn dropped_waiter_is_removed_and_unblocks_next() {
        let gate = Arc::new(ReserveGate::new());
        let g1 = Arc::clone(&gate);
        let head = tokio::spawn(async move {
            g1.acquire_with("cancelled", 30.0, FAST, "gpu", || Err(simulated()))
                .await
        });
        while gate.waiting().is_empty() {
            tokio::time::sleep(FAST).await;
        }
        let g2 = Arc::clone(&gate);
        let next = tokio::spawn(async move {
            g2.acquire_with("next-model", 30.0, FAST, "gpu", || Ok(()))
                .await
        });
        head.abort();
        let _ = head.await;
        assert!(next.await.unwrap().is_ok());
        assert!(gate.waiting().is_empty());
    }

    #[tokio::test]
    async fn cpu_waiters_do_not_queue_behind_gpu_waiters() {
        // Issue #27: the CPU reserve lane is independent of the GPU lane, so a
        // CPU load completes while a GPU head waiter is still blocked.
        let gate = Arc::new(ReserveGate::new());
        let release = Arc::new(AtomicBool::new(false));
        let rel = Arc::clone(&release);
        let g = Arc::clone(&gate);
        let gpu = tokio::spawn(async move {
            g.acquire_with("gpu-model", 30.0, FAST, "gpu", || {
                if rel.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(simulated())
                }
            })
            .await
        });
        // Let the GPU waiter become the head and record a few failed checks.
        tokio::time::sleep(FAST * 3).await;
        let g = Arc::clone(&gate);
        let cpu = tokio::spawn(async move {
            g.acquire_with("cpu-model", 30.0, FAST, "cpu", || Ok(()))
                .await
        });
        let cpu_out = tokio::time::timeout(FAST * 20, cpu)
            .await
            .expect("cpu load timed out behind the gpu head")
            .unwrap();
        assert!(cpu_out.is_ok());
        // The GPU head is still waiting: its lane was untouched.
        {
            let w = gate.waiting();
            assert_eq!(w.len(), 1, "gpu head still queued: {w:?}");
            assert_eq!(w[0]["model"], "gpu-model");
        }
        release.store(true, Ordering::SeqCst);
        assert!(gpu.await.unwrap().is_ok());
        assert!(gate.waiting().is_empty());
    }

    /// Issue #60: a permanent hardware-capacity failure must not queue at
    /// all. Even with a long timeout the check runs once, the ticket is
    /// dropped immediately, and the capacity error is returned.
    #[tokio::test]
    async fn hardware_capacity_fails_fast_without_queueing() {
        let gate = ReserveGate::new();
        let attempts = AtomicU64::new(0);
        let started = Instant::now();
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            gate.acquire_with("giant", 600.0, FAST, "gpu", || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(capacity())
            }),
        )
        .await
        .expect("capacity failure must not wait for the 600s timeout")
        .unwrap_err();
        match out {
            resources::LoadCheckError::HardwareCapacity(cap) => {
                assert!(cap.message.contains("64.0 GiB"), "{}", cap.message);
            }
            other => panic!("expected hardware capacity, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "failed too slowly"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(gate.waiting().is_empty(), "ticket must be dropped at once");
    }

    #[tokio::test]
    async fn nvme_drive_lane_serializes_same_disk_and_allows_distinct_disks() {
        let gate = ReserveGate::new();
        assert!(gate
            .check_or_claim_drive_slot("slot-nvme1", "nvme0n1", 1)
            .is_ok());
        assert!(gate
            .check_or_claim_drive_slot("slot-nvme1", "nvme0n1", 1)
            .is_ok());
        assert!(gate
            .check_or_claim_drive_slot("slot-nvme2", "nvme0n1", 1)
            .is_err());
        assert!(gate
            .check_or_claim_drive_slot("slot-nvme2", "nvme1n1", 1)
            .is_ok());
        gate.release_drive_slot("slot-nvme1");
        assert!(gate
            .check_or_claim_drive_slot("slot-nvme3", "nvme0n1", 1)
            .is_ok());
    }
}
