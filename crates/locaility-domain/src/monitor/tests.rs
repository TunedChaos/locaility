// crates/locaility-domain/src/monitor/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use crate::kit::test_env::unique_temp_dir;

fn mem_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&crate::usage::schema()).unwrap();
    conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
        .unwrap();
    migrate(&conn).unwrap();
    conn
}

fn sample_at(ts: i64, ram_used: Option<f64>, procs: Option<&str>) -> Sample {
    Sample {
        ts,
        cpu_pct: Some(10.0),
        ram_total_gib: Some(16.0),
        ram_used_gib: ram_used,
        ram_avail_gib: Some(8.0),
        swap_total_gib: Some(0.0),
        swap_used_gib: Some(0.0),
        vram_total_gib: None,
        vram_used_gib: None,
        gpu_util_pct: None,
        gpu_power_w: None,
        top_procs: procs
            .map(|p| serde_json::from_str(p).unwrap_or_default())
            .unwrap_or_default(),
    }
}

#[test]
fn migration_creates_tables_and_is_idempotent() {
    let conn = mem_db();
    migrate(&conn).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('monitor_samples', 'monitor_events')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2);
    // Existing usage data survives the additive migration.
    let u: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
        .unwrap();
    assert_eq!(u, 0);
}

#[test]
fn insert_sample_round_trips_procs_and_nulls() {
    let conn = mem_db();
    let s = sample_at(
        1000,
        Some(4.5),
        Some(r#"[{"name":"llama-server","pid":42,"rss_mib":1024.0}]"#),
    );
    insert_sample(&conn, &s, 5).unwrap();
    let latest = latest_sample(&conn).unwrap().expect("sample");
    assert_eq!(latest["ts"], 1000);
    assert_eq!(latest["resolution_s"], 5);
    assert_eq!(latest["cpu_pct"], 10.0);
    assert_eq!(latest["ram_used_gib"], 4.5);
    assert!(latest["vram_used_gib"].is_null());
    let procs = latest["top_procs"].as_array().unwrap();
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0]["name"], "llama-server");
    assert_eq!(procs[0]["pid"], 42);
}

#[test]
fn insert_sample_replaces_same_ts() {
    let conn = mem_db();
    insert_sample(&conn, &sample_at(500, Some(1.0), None), 5).unwrap();
    insert_sample(&conn, &sample_at(500, Some(2.0), None), 5).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM monitor_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn downsample_averages_raw_rows_into_60s_buckets() {
    let conn = mem_db();
    // Two raw samples in the 60 s bucket starting at 600, and one recent
    // raw sample that must stay raw.
    let s1 = sample_at(605, Some(4.0), None);
    let s2 = sample_at(630, Some(8.0), None);
    let recent = sample_at(9000, Some(2.0), None);
    for s in [&s1, &s2, &recent] {
        insert_sample(&conn, s, 5).unwrap();
    }
    // now = 10000, raw retention 1 h (raw_cut = 6400), keep 1 day.
    prune_and_downsample(&conn, 10_000, 1, 1).unwrap();

    let bucket: (i64, f64, f64) = conn
        .query_row(
            "SELECT ts, cpu_pct, ram_used_gib FROM monitor_samples WHERE resolution_s = 60",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(bucket.0, 600);
    assert!((bucket.1 - 10.0).abs() < 1e-9);
    assert!((bucket.2 - 6.0).abs() < 1e-9);

    // Raw rows older than raw_cut are folded into the bucket and deleted.
    let raw: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM monitor_samples WHERE resolution_s = 5 AND ts < 6400",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, 0);
    let recent_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM monitor_samples WHERE resolution_s = 5",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recent_count, 1);
}

#[test]
fn downsample_keeps_peak_ram_procs_json() {
    let conn = mem_db();
    let low = sample_at(
        610,
        Some(1.0),
        Some(r#"[{"name":"small","pid":1,"rss_mib":10.0}]"#),
    );
    let high = sample_at(
        620,
        Some(9.0),
        Some(r#"[{"name":"hog","pid":2,"rss_mib":900.0}]"#),
    );
    insert_sample(&conn, &low, 5).unwrap();
    insert_sample(&conn, &high, 5).unwrap();
    prune_and_downsample(&conn, 10_000, 1, 1).unwrap();
    let procs: String = conn
        .query_row(
            "SELECT top_procs_json FROM monitor_samples WHERE resolution_s = 60",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(procs.contains("hog"), "peak-RAM procs must win: {procs}");
}

#[test]
fn prune_removes_old_samples_and_events() {
    let conn = mem_db();
    insert_sample(&conn, &sample_at(100, None, None), 5).unwrap();
    insert_sample(&conn, &sample_at(200_000, None, None), 5).unwrap();
    conn.execute(
        "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (100, 'oom', 'proc', 'old')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (200_000, 'oom', 'proc', 'new')",
        [],
    )
    .unwrap();
    // now = 300_000, keep 1 day: everything here is older than the cut.
    prune_and_downsample(&conn, 300_000, 1, 1).unwrap();
    let samples: i64 = conn
        .query_row("SELECT COUNT(*) FROM monitor_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(samples, 0);
    let events: i64 = conn
        .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events, 0);
}

#[test]
fn cpu_pct_between_is_a_simple_delta() {
    assert_eq!(cpu_pct_between((100, 50), (200, 100)), Some(50.0));
    assert_eq!(cpu_pct_between((100, 100), (200, 200)), Some(0.0));
    assert_eq!(cpu_pct_between((50, 50), (50, 50)), None);
}

#[test]
fn meminfo_gib_converts_kib() {
    let text = "MemTotal:       16384000 kB\nMemFree:        1000 kB\n";
    assert!((meminfo_gib(text, "MemTotal:").unwrap() - 16384000.0 / 1048576.0).abs() < 1e-9);
    assert!(meminfo_gib(text, "SwapTotal:").is_none());
}

#[test]
fn sample_once_first_call_has_no_cpu_delta() {
    let (s, _) = sample_once(None, 4);
    assert!(s.cpu_pct.is_none());
    assert!(s.ts > 0);
    // Top-process list respects the limit (empty on non-Linux).
    assert!(s.top_procs.len() <= 4);
}

#[test]
fn crash_lines_classify_and_extract() {
    let text = "\
2026-12-19T12:00:01.123456+00:00 host kernel: Out of memory: Killed process 1234 (bigbin) total-vm:1000kB
2026-12-19T12:00:02.000000+00:00 host kernel: myproc[4321]: segfault at 0 ip 0000 sp 0000 error 4
Dec 19 12:00:03 host kernel: something[9]: traps: bad instruction
random noise line that matches nothing
2026-12-19T12:00:05+00:00 host kernel: python3[55]: core dumped
";
    let events = parse_crash_lines(text, "journal", 999);
    assert_eq!(events.len(), 4);
    let oom = &events[0];
    assert_eq!(oom.kind, "oom");
    assert_eq!(oom.process.as_deref(), Some("bigbin"));
    assert_eq!(oom.pid, Some(1234));
    // ISO prefix parsed, not the fallback.
    assert!(oom.ts != 999);
    let crash = &events[1];
    assert_eq!(crash.kind, "crash");
    assert_eq!(crash.process.as_deref(), Some("myproc"));
    assert_eq!(crash.pid, Some(4321));
    // No ISO prefix on this line: fallback timestamp.
    assert_eq!(events[2].ts, 999);
    assert_eq!(events[2].kind, "crash");
    assert_eq!(events[2].source, "journal");
    // The core-dump line keeps its ISO prefix and its process.
    assert_eq!(events[3].kind, "crash");
    assert!(events[3].ts != 999);
    assert_eq!(events[3].process.as_deref(), Some("python3"));
    assert_eq!(events[3].pid, Some(55));
}

#[test]
fn extract_process_handles_both_kernel_shapes() {
    let (name, pid) = extract_process("kernel: Killed process 77 (zed) total-vm");
    assert_eq!(name.as_deref(), Some("zed"));
    assert_eq!(pid, Some(77));
    let (name, pid) = extract_process("kernel: llama-server[88]: segfault at 0");
    assert_eq!(name.as_deref(), Some("llama-server"));
    assert_eq!(pid, Some(88));
    let (name, pid) = extract_process("nothing here");
    assert!(name.is_none() && pid.is_none());
}

#[test]
fn insert_events_dedupes_on_ts_kind_summary() {
    let conn = mem_db();
    let e = parse_crash_lines("Out of memory: Killed process 1 (x)", "dmesg", 500);
    insert_events(&conn, &e).unwrap();
    insert_events(&conn, &e).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn record_oom_delta_tags_top_process_and_dedupes() {
    let conn = mem_db();
    let top = Proc {
        name: "hog".to_string(),
        pid: 5,
        rss_mib: 1.0,
    };
    record_oom_delta(&conn, 700, 2, Some(&top)).unwrap();
    record_oom_delta(&conn, 700, 2, Some(&top)).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let (kind, proc, source): (String, Option<String>, String) = conn
        .query_row(
            "SELECT kind, process, source FROM monitor_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(kind, "oom");
    assert_eq!(proc.as_deref(), Some("hog"));
    assert_eq!(source, "proc");
}

#[test]
fn parse_time_spec_covers_all_forms() {
    let now = 1_700_000_600;
    assert_eq!(parse_time_spec("now", now, 0).unwrap(), now);
    assert_eq!(parse_time_spec("latest", now, 123).unwrap(), 123);
    assert_eq!(parse_time_spec("-10m", now, 0).unwrap(), now - 600);
    assert_eq!(parse_time_spec("-2h", now, 0).unwrap(), now - 7200);
    assert_eq!(parse_time_spec("-30s", now, 0).unwrap(), now - 30);
    assert_eq!(parse_time_spec("5m", now, 0).unwrap(), now - 300);
    assert_eq!(
        parse_time_spec("1700000000", now, 0).unwrap(),
        1_700_000_000
    );
    // 2023-11-14T22:13:20Z == 1700000000
    assert_eq!(
        parse_time_spec("2023-11-14T22:13:20", now, 0).unwrap(),
        1_700_000_000
    );
    assert_eq!(
        parse_time_spec("2023-11-14 22:13:20", now, 0).unwrap(),
        1_700_000_000
    );
    assert!(parse_time_spec("not-a-time", now, 0).is_err());
    assert!(parse_time_spec("", now, 0).is_err());
}

#[test]
fn query_around_windows_and_peaks() {
    let conn = mem_db();
    // Samples outside, at, and after the target.
    insert_sample(&conn, &sample_at(500, Some(1.0), None), 5).unwrap();
    insert_sample(&conn, &sample_at(900, Some(7.0), None), 5).unwrap();
    insert_sample(&conn, &sample_at(1030, Some(3.0), None), 5).unwrap();
    conn.execute(
        "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (1000, 'oom', 'proc', 'boom')",
        [],
    )
    .unwrap();
    let w = query_around(&conn, 1000, 300, 60).unwrap();
    assert_eq!(w["from"], 700);
    assert_eq!(w["to"], 1060);
    let samples = w["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0]["ts"], 900);
    assert_eq!(samples[1]["ts"], 1030);
    assert_eq!(w["events"].as_array().unwrap().len(), 1);
    assert_eq!(w["peak"]["max_ram_used_gib"], 7.0);
    assert_eq!(w["peak"]["max_cpu_pct"], 10.0);
}

#[test]
fn build_payload_latest_targets_the_newest_event() {
    let conn = mem_db();
    insert_sample(&conn, &sample_at(2000, Some(2.0), None), 5).unwrap();
    conn.execute(
        "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (1900, 'crash', 'journal', 'x')",
        [],
    )
    .unwrap();
    let cfg = MonitorConfig::default();
    let payload = build_payload(&conn, &cfg, "latest", 100, 50, 10, 2100).unwrap();
    assert_eq!(payload["window"]["target"], 1900);
    assert_eq!(payload["latest_sample"]["ts"], 2000);
    assert_eq!(payload["events"].as_array().unwrap().len(), 1);
    assert_eq!(payload["config"]["interval_s"], 5);
    // Bad spec is an error, not a panic.
    assert!(build_payload(&conn, &cfg, "??", 100, 50, 10, 2100).is_err());
}

#[test]
fn config_load_reads_overrides_and_clamps() {
    let dir = unique_temp_dir("locaility-monitor-config");
    let path = dir.join("config.json");
    std::fs::write(
        &path,
        r#"{"monitor": {"enabled": false, "interval_s": 0, "raw_retention_hours": 48, "retention_days": 14, "top_procs": 3}}"#,
    )
    .unwrap();
    let cfg = load_config(&path);
    assert!(!cfg.enabled);
    assert_eq!(cfg.interval_s, 1, "interval_s clamps to a minimum of 1");
    assert_eq!(cfg.raw_retention_hours, 48);
    assert_eq!(cfg.retention_days, 14);
    assert_eq!(cfg.top_procs, 3);
    // Missing file and missing keys fall back to defaults.
    assert_eq!(
        load_config(&dir.join("nope.json")),
        MonitorConfig::default()
    );
    std::fs::write(&path, "{}").unwrap();
    assert_eq!(load_config(&path), MonitorConfig::default());
}

#[test]
fn read_top_procs_respects_limit() {
    let procs = read_top_procs(3);
    assert!(procs.len() <= 3);
    for w in procs.windows(2) {
        assert!(w[0].rss_mib >= w[1].rss_mib);
    }
}

#[test]
fn breakpoint_traps_are_ignored_but_real_faults_stay_crashes() {
    let text = "\
2026-12-18T22:23:18-05:00 host kernel: traps: chrome[694727] trap int3 ip:0000556c sp:00007fffa error:0 in chrome[c6cac2a]
2026-12-19T12:00:02.000000+00:00 host kernel: traps: app[12] general protection fault ip:1 sp:2 error:0
2026-12-19T12:00:03.000000+00:00 host kernel: traps: bad[13] invalid opcode ip:1 sp:2 error:0
2026-12-19T12:00:04.000000+00:00 host kernel: app[14]: segfault at 0 ip 0 sp 0 error 4
2026-12-19T12:00:05.000000+00:00 host kernel: oom-kill:constraint=CONSTRAINT_NONE
";
    let events = parse_crash_lines(text, "journal", 999);
    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|e| !e.summary.contains("int3")));
    assert_eq!(events[0].kind, "crash");
    assert!(events[0].summary.contains("general protection"));
    assert_eq!(events[1].kind, "crash");
    assert_eq!(events[3].kind, "oom");
}

#[test]
fn migration_upgrades_legacy_sample_json_and_partial_tables_losslessly() {
    // 1. Pre-freeze 0.x schema: `(ts INTEGER PRIMARY KEY, sample_json TEXT NOT NULL)`.
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE monitor_samples (ts INTEGER PRIMARY KEY, sample_json TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO monitor_samples (ts, sample_json) VALUES (1500, ?1)",
        [r#"{"resolution_s":10,"cpu_pct":42.5,"ram_total_gib":32.0,"ram_used_gib":12.25,"top_procs":[{"name":"llama-server","pid":77,"rss_mib":2048.0}]}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO monitor_samples (ts, sample_json) VALUES (1505, '{\"ok\":true}')",
        [],
    )
    .unwrap();

    migrate(&conn).unwrap();
    // Idempotent second run.
    migrate(&conn).unwrap();

    // Exact frozen v1 column list (no leftover NOT NULL `sample_json` column).
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(monitor_samples)")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(
        cols,
        vec![
            "ts",
            "resolution_s",
            "cpu_pct",
            "ram_total_gib",
            "ram_used_gib",
            "ram_avail_gib",
            "swap_total_gib",
            "swap_used_gib",
            "vram_total_gib",
            "vram_used_gib",
            "gpu_util_pct",
            "gpu_power_w",
            "top_procs_json",
        ]
    );

    // Legacy rows survived and parsed JSON fields where present, and new inserts succeed!
    insert_sample(&conn, &sample_at(1600, Some(9.5), None), 5).unwrap();
    let payload = build_payload(
        &conn,
        &MonitorConfig::default(),
        "latest",
        200,
        50,
        10,
        1605,
    )
    .expect("build_payload succeeds after legacy migration");
    assert_eq!(payload["latest_sample"]["ts"], 1600);
    let samples = payload["window"]["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 3);
    assert_eq!(samples[0]["ts"], 1500);
    assert_eq!(samples[0]["resolution_s"], 10);
    assert_eq!(samples[0]["cpu_pct"], 42.5);
    assert_eq!(samples[0]["ram_used_gib"], 12.25);
    assert_eq!(samples[0]["top_procs"][0]["name"], "llama-server");
    assert_eq!(samples[1]["ts"], 1505);
    assert_eq!(samples[1]["resolution_s"], 5);

    // 2. Partial table missing `resolution_s` and `gpu_power_w` without `sample_json`.
    let conn2 = Connection::open_in_memory().unwrap();
    conn2
        .execute_batch("CREATE TABLE monitor_samples (ts INTEGER PRIMARY KEY, cpu_pct REAL);")
        .unwrap();
    conn2
        .execute(
            "INSERT INTO monitor_samples (ts, cpu_pct) VALUES (2000, 15.0)",
            [],
        )
        .unwrap();
    migrate(&conn2).unwrap();
    insert_sample(&conn2, &sample_at(2005, Some(6.0), None), 5).unwrap();
    let latest2 = latest_sample(&conn2).unwrap().unwrap();
    assert_eq!(latest2["ts"], 2005);
    assert_eq!(latest2["resolution_s"], 5);
}
