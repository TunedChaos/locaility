// gateway/src/reserve_gate.rs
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

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::resources;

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

/// RAII guard that removes a waiter from the FIFO queue if the future is
/// cancelled/dropped (for example when a scheduler deadline fires).
struct QueueGuard<'a> {
    gate: &'a ReserveGate,
    id: u64,
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        let mut q = self.gate.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|e| e.id != self.id);
    }
}

/// The FIFO reserve queue. One process-wide instance serves the gateway
/// scheduler, admin loads and the CLI paths; tests build their own.
#[derive(Default)]
pub struct ReserveGate {
    queue: Mutex<VecDeque<Entry>>,
}

impl ReserveGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wait for the resource reserve in FIFO order, then return `Ok(())` when
    /// `check` passes. `timeout_s <= 0` keeps the old behavior: run `check`
    /// once and return its refusal without queueing.
    pub async fn acquire(
        &self,
        model: &str,
        timeout_s: f64,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        self.acquire_with(model, timeout_s, POLL, check).await
    }

    /// Same as `acquire` with an explicit re-check interval (tests use a
    /// short one so they do not wait a full second per attempt).
    pub(crate) async fn acquire_with(
        &self,
        model: &str,
        timeout_s: f64,
        poll: Duration,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        if !timeout_s.is_finite() || timeout_s <= 0.0 {
            return check();
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let position = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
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
                let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.front().is_some_and(|e| e.id == id)
            };
            if is_head {
                match check() {
                    Ok(()) => {
                        let waited = {
                            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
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
                    Err(reason) => {
                        if !logged_queue {
                            eprintln!(
                                "locaility-gateway: model '{model}' queued for the resource reserve ({reason})"
                            );
                            logged_queue = true;
                        }
                        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(e) = q.iter_mut().find(|e| e.id == id) {
                            e.reason = Some(reason);
                        }
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let (waited, reason) = {
                    let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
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
                return Err(msg);
            }
            tokio::time::sleep(poll.min(remaining)).await;
        }
    }

    /// Loads currently waiting for the resource reserve, in FIFO order.
    pub fn waiting(&self) -> Vec<Value> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|e| {
                json!({
                    "model": e.model,
                    "waited_s": (e.since.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                    "reason": e.reason,
                })
            })
            .collect()
    }
}

static GATE: OnceLock<ReserveGate> = OnceLock::new();

fn global() -> &'static ReserveGate {
    GATE.get_or_init(ReserveGate::new)
}

/// Wait for the resource reserve before loading a model of `need_gib`, then
/// return `Ok(())`. The timeout comes from `resources.load_queue_timeout_s`
/// in `<state_dir>/config.json`; `default_timeout_s` (the gateway
/// `queue_timeout_s`) applies when the key is unset.
pub async fn acquire(
    state_dir: &std::path::Path,
    model: &str,
    need_gib: Option<f64>,
    default_timeout_s: f64,
) -> Result<(), String> {
    let timeout = resources::load_queue_timeout_s(state_dir).unwrap_or(default_timeout_s);
    global()
        .acquire(model, timeout, || {
            resources::check_load(state_dir, need_gib)
        })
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

    #[tokio::test]
    async fn refused_load_waits_then_starts() {
        let gate = ReserveGate::new();
        let attempts = AtomicU64::new(0);
        let started = Instant::now();
        let out = gate
            .acquire_with("m", 10.0, FAST, || {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Err("resource reserve: simulated".to_string())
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
            g.acquire_with("a", 30.0, FAST, || {
                ord.lock().unwrap().push("a".to_string());
                if rel.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err("resource reserve: simulated".to_string())
                }
            })
            .await
        });
        // Let A become the head and record a few failed checks.
        tokio::time::sleep(FAST * 3).await;
        let g = Arc::clone(&gate);
        let ord = Arc::clone(&order);
        let b = tokio::spawn(async move {
            g.acquire_with("b", 30.0, FAST, || {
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
            .acquire_with("m", 0.1, FAST, || {
                Err("resource reserve: loading needs about 40.0 GiB RAM".to_string())
            })
            .await;
        let err = out.unwrap_err();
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
            .acquire_with("m", 0.0, FAST, || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err("resource reserve: simulated".to_string())
            })
            .await;
        assert_eq!(
            out.unwrap_err(),
            "resource reserve: simulated",
            "timeout 0 keeps the old refuse-immediately behavior"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(gate.waiting().is_empty());
    }

    // The env lock stays held across the await on purpose: the whole point is
    // that no other test can flip LOCAILITY_SKIP_RESERVE_CHECK while the gate
    // is checking, so the refusal stays deterministic. The wait is 0.1 s and
    // lock_env() is only ever used by tests, so this cannot deadlock.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn acquire_reads_timeout_from_state_config() {
        // Real check_load with an impossible size: the gate must bound the wait
        // by resources.load_queue_timeout_s from <state_dir>/config.json, not
        // by the caller default (600 s), and report the last reserve reason.
        let _lock = crate::kit::test_env::lock_env();
        let _g = crate::kit::test_env::EnvGuard::remove("LOCAILITY_SKIP_RESERVE_CHECK");
        let dir = crate::kit::test_env::unique_temp_dir("locaility-gate-timeout-test");
        std::fs::write(
            dir.join("config.json"),
            r#"{"resources": {"load_queue_timeout_s": 0.1}}"#,
        )
        .unwrap();
        let out = super::acquire(&dir, "huge-model", Some(1e9), 600.0).await;
        let err = out.unwrap_err();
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
            g.acquire_with("big-model", 30.0, FAST, || {
                if rel.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err("resource reserve: simulated".to_string())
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
            g1.acquire_with("cancelled", 30.0, FAST, || {
                Err("resource reserve: simulated".to_string())
            })
            .await
        });
        while gate.waiting().is_empty() {
            tokio::time::sleep(FAST).await;
        }
        let g2 = Arc::clone(&gate);
        let next =
            tokio::spawn(async move { g2.acquire_with("next-model", 30.0, FAST, || Ok(())).await });
        head.abort();
        let _ = head.await;
        assert!(next.await.unwrap().is_ok());
        assert!(gate.waiting().is_empty());
    }
}
