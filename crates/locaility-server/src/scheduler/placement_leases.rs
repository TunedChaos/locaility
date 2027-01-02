// crates/locaility-server/src/scheduler/placement_leases.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Temporary slot placement leases with TTL tracking and expiration queries
//! for dynamic per-task model placement (issue #48).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const DEFAULT_TTL_S: u64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemporaryLease {
    pub slot: String,
    pub node: String,
    pub previous_model: Option<String>,
    pub assigned_model: String,
    pub expires_at_ms: i64,
}

#[derive(Default)]
pub struct PlacementLeaseTracker {
    leases: Mutex<HashMap<String, Vec<TemporaryLease>>>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl PlacementLeaseTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(
        &self,
        task_id: &str,
        slot: &str,
        node: &str,
        previous_model: Option<String>,
        assigned_model: &str,
        ttl_s: Option<u64>,
    ) -> TemporaryLease {
        let lease = TemporaryLease {
            slot: slot.to_string(),
            node: node.to_string(),
            previous_model,
            assigned_model: assigned_model.to_string(),
            expires_at_ms: now_ms()
                + ttl_s
                    .unwrap_or(DEFAULT_TTL_S)
                    .clamp(5, 86_400)
                    .saturating_mul(1000) as i64,
        };
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(task_id.to_string())
            .or_default()
            .push(lease.clone());
        lease
    }

    pub fn release(&self, task_id: &str) -> Vec<TemporaryLease> {
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(task_id).unwrap_or_default()
    }

    pub fn expired_leases(&self, current_ms: i64) -> Vec<(String, TemporaryLease)> {
        let mut out = Vec::new();
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        for (task, leases) in map.iter_mut() {
            let mut keep = Vec::new();
            for l in leases.drain(..) {
                if l.expires_at_ms <= current_ms {
                    out.push((task.clone(), l));
                } else {
                    keep.push(l);
                }
            }
            *leases = keep;
        }
        map.retain(|_, v| !v.is_empty());
        out
    }
}
