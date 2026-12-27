// gateway/src/task_holds_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

fn temp_db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("locaility-gateway-taskholds-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("locaility.db")
}

fn holds(path: &std::path::Path) -> TaskHolds {
    TaskHolds::new(path, 3600, 60, 60, 60, 5).unwrap()
}

fn req(id: &str) -> TaskRequest {
    TaskRequest {
        id: id.to_string(),
        pid: Some(1),
        steps_declared: None,
        step: None,
    }
}

/// A pid that is guaranteed gone: spawn and reap a trivial child.
fn dead_pid() -> u32 {
    let Ok(mut child) = std::process::Command::new("true").spawn() else {
        return u32::MAX;
    };
    let pid = child.id();
    let _ = child.wait(); // reap it so /proc/<pid> disappears
    pid
}

fn insert_hold(h: &TaskHolds, task: &str, slot: &str, pid: Option<i64>, last_seen: f64) {
    let conn = h.conn.lock().unwrap();
    conn.execute(
        "INSERT INTO task_holds
           (task_id, slot_name, model, owner_pid, owner_host,
            steps_declared, steps_done, rounds, created_at, last_seen)
         VALUES (?1, ?2, 'm', ?3, '', NULL, 0, 0, ?4, ?4)",
        params![task, slot, pid, last_seen],
    )
    .unwrap();
}

#[test]
fn bind_claims_and_rebind_keeps_progress() {
    let path = temp_db("bind");
    let h = holds(&path);
    let r = TaskRequest {
        id: "t1".into(),
        pid: Some(1),
        steps_declared: Some(3),
        step: Some(1),
    };
    h.bind_sync("t1", "big", "m", &r).unwrap();
    let holds = h.list_holds_sync().unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0]["steps_declared"], 3);
    assert_eq!(holds[0]["steps_done"], 1);
    assert_eq!(holds[0]["rounds"], 0);
    // Rebind with a higher step marker moves progress forward only.
    let r2 = TaskRequest {
        step: Some(2),
        ..req("t1")
    };
    h.bind_sync("t1", "big", "m", &r2).unwrap();
    let holds = h.list_holds_sync().unwrap();
    assert_eq!(holds[0]["steps_done"], 2);
    // A lower marker never regresses progress.
    let r3 = TaskRequest {
        step: Some(1),
        ..req("t1")
    };
    h.bind_sync("t1", "big", "m", &r3).unwrap();
    assert_eq!(h.list_holds_sync().unwrap()[0]["steps_done"], 2);
}

#[test]
fn finalize_counts_rounds_and_caps() {
    let path = temp_db("rounds");
    let h = holds(&path); // fix_round_cap = 5
    h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
    for _ in 0..4 {
        assert_eq!(h.finalize_sync("t1", "big").unwrap(), None);
    }
    assert!(h.has_hold_sync("t1").unwrap());
    // The fifth round hits the cap and auto-releases.
    assert_eq!(h.finalize_sync("t1", "big").unwrap().as_deref(), Some("t1"));
    assert!(!h.has_hold_sync("t1").unwrap());
}

#[test]
fn finalize_auto_releases_on_declared_steps() {
    let path = temp_db("steps");
    let h = holds(&path);
    let r = TaskRequest {
        steps_declared: Some(2),
        step: Some(2),
        ..req("t1")
    };
    h.bind_sync("t1", "big", "m", &r).unwrap();
    assert_eq!(h.finalize_sync("t1", "big").unwrap().as_deref(), Some("t1"));
    assert!(!h.has_hold_sync("t1").unwrap());
}

#[test]
fn finalize_respects_declared_steps_above_fix_round_cap() {
    let path = temp_db("steps-above-cap");
    let h = holds(&path); // fix_round_cap = 5
    let r = TaskRequest {
        steps_declared: Some(8),
        step: Some(0),
        ..req("bench-1")
    };
    h.bind_sync("bench-1", "slot1", "qwen4", &r).unwrap();
    for _ in 0..7 {
        assert_eq!(h.finalize_sync("bench-1", "slot1").unwrap(), None);
    }
    assert!(h.has_hold_sync("bench-1").unwrap());
    assert_eq!(
        h.finalize_sync("bench-1", "slot1").unwrap().as_deref(),
        Some("bench-1")
    );
    assert!(!h.has_hold_sync("bench-1").unwrap());
}

#[test]
fn hold_without_steps_survives_finalize() {
    let path = temp_db("nosteps");
    let h = holds(&path);
    h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
    h.finalize_sync("t1", "big").unwrap();
    assert!(h.has_hold_sync("t1").unwrap());
    // Explicit release frees it and reports the slot.
    assert_eq!(
        h.release_sync("t1").unwrap(),
        vec![("t1".to_string(), "big".to_string())]
    );
    assert!(!h.has_hold_sync("t1").unwrap());
}

#[test]
fn release_all_clears_every_task() {
    let path = temp_db("releaseall");
    let h = holds(&path);
    h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
    h.bind_sync("t2", "small", "m", &req("t2")).unwrap();
    let freed = h.release_all_sync().unwrap();
    assert_eq!(freed.len(), 2);
    assert!(h.list_holds_sync().unwrap().is_empty());
}

#[test]
fn heartbeat_refreshes_or_misses() {
    let path = temp_db("heartbeat");
    let h = holds(&path);
    assert!(!h.heartbeat_sync("nope").unwrap());
    h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
    let conn = h.conn.lock().unwrap();
    conn.execute(
        "UPDATE task_holds SET last_seen = 1 WHERE task_id = 't1'",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(h.heartbeat_sync("t1").unwrap());
    let idle = h.list_holds_sync().unwrap()[0]["idle_s"].as_f64().unwrap();
    assert!(idle < 5.0, "idle_s after heartbeat: {idle}");
}

#[test]
fn sweep_expires_crashed_remote_and_stale_holds() {
    let path = temp_db("sweep");
    let h = TaskHolds::new(&path, 60, 60, 60, 60, 5).unwrap();
    let now = epoch_now();
    // Crash: local pid gone, past the grace window.
    insert_hold(&h, "crashed", "big", Some(dead_pid() as i64), now - 120.0);
    // Remote: no pid, heartbeat stale.
    insert_hold(&h, "remote", "big", None, now - 120.0);
    // Safety expiry: owner alive but no activity past hold_expiry_s.
    insert_hold(&h, "stale", "big", Some(1), now - 120.0);
    // Fresh crash inside the grace window stays.
    insert_hold(&h, "fresh-crash", "big", Some(dead_pid() as i64), now - 1.0);
    // Stale queue ticket is pruned.
    {
        let conn = h.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO task_queue (task_id, model, queued_at, last_seen)
             VALUES ('q1', 'm', 1, 1)",
            [],
        )
        .unwrap();
    }
    let out = h.sweep_sync().unwrap();
    let mut freed: Vec<String> = out.freed.iter().map(|(t, _)| t.clone()).collect();
    freed.sort();
    assert_eq!(freed, vec!["crashed", "remote", "stale"]);
    assert_eq!(out.pruned, vec!["q1".to_string()]);
    let left = h.list_holds_sync().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["task"], "fresh-crash");
    assert!(h.list_queue_sync().unwrap().is_empty());
}

#[test]
fn queue_keeps_fifo_place_across_reconnect() {
    let path = temp_db("queue");
    let h = holds(&path);
    h.enqueue_sync("t1", "big").unwrap();
    h.enqueue_sync("t2", "big").unwrap();
    let conn = h.conn.lock().unwrap();
    conn.execute(
        "UPDATE task_queue SET queued_at = 10 WHERE task_id = 't1'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE task_queue SET queued_at = 20 WHERE task_id = 't2'",
        [],
    )
    .unwrap();
    drop(conn);
    // t1 reconnects: place is kept, only last_seen refreshes.
    h.enqueue_sync("t1", "big").unwrap();
    let rows = h.list_queue_sync().unwrap();
    assert_eq!(rows[0]["task"], "t1");
    assert_eq!(rows[0]["queued_at"], json!(10.0));
    assert_eq!(rows[1]["task"], "t2");
    h.dequeue_sync("t1").unwrap();
    assert_eq!(h.list_queue_sync().unwrap().len(), 1);
}

#[test]
fn holds_survive_reopen() {
    let path = temp_db("reopen");
    {
        let h = holds(&path);
        h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
        h.enqueue_sync("t2", "big").unwrap();
    }
    // A fresh instance (gateway restart) sees the same rows.
    let h = holds(&path);
    assert_eq!(
        h.restore_sync().unwrap(),
        vec![("t1".to_string(), "big".to_string())]
    );
    assert!(h.has_hold_sync("t1").unwrap());
    assert_eq!(h.list_queue_sync().unwrap().len(), 1);
}
