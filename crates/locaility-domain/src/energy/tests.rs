// crates/locaility-domain/src/energy/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use rusqlite::Connection;

use super::*;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn mem_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&crate::usage::schema()).unwrap();
    conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
        .unwrap();
    migrate(&conn).unwrap();
    conn
}

fn write_config(dir: &Path, body: &str) -> std::path::PathBuf {
    let path = dir.join("config.json");
    fs::write(&path, body).unwrap();
    path
}

fn reading(gpu: Option<f64>, cpu: Option<f64>, gen: Option<f64>) -> EnergyReading {
    EnergyReading {
        gpu_w: gpu,
        cpu_w: cpu,
        wall_w: None,
        generation_w: gen,
        cpu_estimated: false,
    }
}

#[test]
fn migration_creates_energy_samples() {
    let conn = mem_db();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='energy_samples'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    // Idempotent.
    migrate(&conn).unwrap();
}

#[test]
fn config_defaults_when_missing() {
    let cfg = load_config(None);
    assert!(cfg.enabled);
    assert_eq!(cfg.interval_s, 10);
    assert_eq!(cfg.retention_days, 31);
    assert_eq!(cfg.cost_per_kwh, None);
    assert_eq!(cfg.currency, "USD");
    assert!(cfg.generation.is_none());
    assert_eq!(cfg.surplus_threshold_w, 0.0);
    assert_eq!(cfg.idle_baseline_w, None);
}

#[test]
fn config_overrides_and_clamps() {
    let dir = unique_temp_dir("locaility-energy-config");
    let path = write_config(
        &dir,
        r#"{"energy": {"enabled": false, "interval_s": 0, "retention_days": 7,
            "cost_per_kwh": 0.12, "currency": "EUR",
            "surplus_threshold_w": 50.0, "idle_baseline_w": 25.0}}"#,
    );
    let cfg = load_config(Some(&path));
    assert!(!cfg.enabled);
    assert_eq!(cfg.interval_s, 1, "interval_s clamps to a minimum of 1");
    assert_eq!(cfg.retention_days, 7);
    assert_eq!(cfg.cost_per_kwh, Some(0.12));
    assert_eq!(cfg.currency, "EUR");
    assert_eq!(cfg.surplus_threshold_w, 50.0);
    assert_eq!(cfg.idle_baseline_w, Some(25.0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_generation_requires_kind_and_target() {
    let dir = unique_temp_dir("locaility-energy-gen");
    // kind without target: ignored.
    let path = write_config(
        &dir,
        r#"{"energy": {"generation": {"kind": "file", "unit": "w"}}}"#,
    );
    assert!(load_config(Some(&path)).generation.is_none());
    // url kind with a url: kept, unit normalised.
    let path = write_config(
        &dir,
        r#"{"energy": {"generation": {"kind": "url", "url": "http://x.invalid/p", "unit": "KW"}}}"#,
    );
    let g = load_config(Some(&path)).generation.unwrap();
    assert_eq!(g.kind, "url");
    assert_eq!(g.unit, "kw");
    // file kind with a path: kept.
    let path = write_config(
        &dir,
        r#"{"energy": {"generation": {"kind": "file", "path": "/tmp/gen.txt"}}}"#,
    );
    let g = load_config(Some(&path)).generation.unwrap();
    assert_eq!(g.kind, "file");
    assert_eq!(g.unit, "w", "missing unit defaults to w");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_override_parses_json() {
    let lock = lock_env();
    let _g = EnvGuard::remove("LOCAILITY_TEST_ENERGY");
    assert_eq!(test_override(), None);
    let _g = EnvGuard::set("LOCAILITY_TEST_ENERGY", r#"{"gpu_w": 12.5, "cpu_w": 8.0}"#);
    assert_eq!(test_override(), Some((Some(12.5), Some(8.0), None)));
    let _g = EnvGuard::set("LOCAILITY_TEST_ENERGY", "not json");
    assert_eq!(test_override(), None, "garbage falls through");
    drop(_g);
    drop(lock);
}

#[test]
fn integrate_seeds_then_accumulates() {
    // A 3600 s step needs an interval whose 10x gap threshold covers it,
    // so use 400 s (gap threshold 4000 s).
    let interval = 400;
    // First reading only seeds the counters.
    let (wh, elapsed) = integrate(None, 1000, reading(Some(10.0), Some(5.0), None), interval);
    assert_eq!(wh, WhState::default());
    assert_eq!(elapsed, 400.0);
    // 10 W average over 3600 s = 10 Wh.
    let prev = (
        1000,
        reading(Some(10.0), Some(5.0), None),
        WhState::default(),
    );
    let (wh, elapsed) = integrate(
        Some(prev),
        4600,
        reading(Some(10.0), Some(5.0), None),
        interval,
    );
    assert_eq!(elapsed, 3600.0);
    assert!((wh.gpu_wh - 10.0).abs() < 1e-9);
    assert!((wh.cpu_wh - 5.0).abs() < 1e-9);
    // Midpoint averaging: 0 -> 20 W over an hour is 10 Wh.
    let prev = (1000, reading(Some(0.0), None, None), WhState::default());
    let (wh, _) = integrate(Some(prev), 4600, reading(Some(20.0), None, None), interval);
    assert!((wh.gpu_wh - 10.0).abs() < 1e-9);
}

#[test]
fn integrate_skips_gaps_over_ten_intervals() {
    let prev = (
        1000,
        reading(Some(10.0), Some(5.0), None),
        WhState::default(),
    );
    // 10x interval (100 s) is still integrated; 10x+1 s is skipped.
    let (wh, elapsed) = integrate(
        Some(prev),
        1000 + 100,
        reading(Some(10.0), Some(5.0), None),
        10,
    );
    assert_eq!(elapsed, 100.0);
    assert!(wh.gpu_wh > 0.0);
    let prev = (
        1000,
        reading(Some(10.0), Some(5.0), None),
        WhState::default(),
    );
    let (wh, elapsed) = integrate(
        Some(prev),
        1000 + 101,
        reading(Some(10.0), Some(5.0), None),
        10,
    );
    assert_eq!(elapsed, 101.0);
    assert_eq!(wh, WhState::default(), "gap skips accumulation");
}

#[test]
fn rapl_delta_handles_wraparound() {
    // Simple forward delta in joules.
    assert!((rapl_delta(100.0, 300.0, None) - 0.0002).abs() < 1e-12);
    // Wraparound: range 1e6, prev 900k, cur 100k -> 200k uJ = 0.2 J.
    let d = rapl_delta(900_000.0, 100_000.0, Some(1_000_000.0));
    assert!((d - 0.2).abs() < 1e-9);
    // Wrapped with no range: 0 J for that step, never negative.
    assert_eq!(rapl_delta(900_000.0, 100_000.0, None), 0.0);
}

#[test]
fn parse_generation_variants() {
    // Bare number.
    assert_eq!(parse_generation_value(&json!(123.4), "w"), Some(123.4));
    // JSON watts field.
    assert_eq!(
        parse_generation_value(&json!({"watts": 50.0}), "w"),
        Some(50.0)
    );
    // JSON kw field scales to watts.
    assert_eq!(
        parse_generation_value(&json!({"kw": 1.5}), "w"),
        Some(1500.0)
    );
    // unit "kw" scales a bare number too.
    assert_eq!(parse_generation_value(&json!(2.0), "kw"), Some(2000.0));
    // Invalid: strings, negatives, non-finite, null.
    assert_eq!(parse_generation_value(&json!("abc"), "w"), None);
    assert_eq!(parse_generation_value(&json!(-5.0), "w"), None);
    assert_eq!(parse_generation_value(&Value::Null, "w"), None);
}

#[tokio::test]
async fn generation_file_read() {
    let dir = unique_temp_dir("locaility-energy-file");
    let path = dir.join("gen.txt");
    fs::write(&path, "123.4\n").unwrap();
    let cfg = EnergyConfig {
        generation: Some(GenerationConfig {
            kind: "file".into(),
            path: Some(path.to_string_lossy().into_owned()),
            url: None,
            unit: "w".into(),
        }),
        ..Default::default()
    };
    assert_eq!(read_generation(&cfg).await, Some(123.4));
    // JSON file with a watts field.
    fs::write(&path, "{\"watts\": 42}").unwrap();
    assert_eq!(read_generation(&cfg).await, Some(42.0));
    // Missing file: None, no panic.
    fs::remove_file(&path).unwrap();
    assert_eq!(read_generation(&cfg).await, None);
    // Unconfigured: None.
    assert_eq!(read_generation(&EnergyConfig::default()).await, None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn net_and_surplus_from_sample() {
    // Generation known: net = total - generation.
    let s = build_sample(
        1000,
        &reading(Some(100.0), Some(20.0), Some(50.0)),
        WhState::default(),
        10.0,
    );
    assert_eq!(s.total_w, Some(120.0));
    assert_eq!(s.net_w, Some(70.0));
    // Generation unknown: net is null.
    let s = build_sample(
        1000,
        &reading(Some(100.0), None, None),
        WhState::default(),
        10.0,
    );
    assert_eq!(s.total_w, Some(100.0));
    assert_eq!(s.net_w, None);
    // No sensors at all.
    let s = build_sample(1000, &reading(None, None, None), WhState::default(), 10.0);
    assert_eq!(s.total_w, None);
    assert_eq!(s.net_w, None);
}

fn insert_at(conn: &Connection, ts: i64, net: Option<f64>, gen: Option<f64>, gpu_wh: f64) {
    let s = EnergySample {
        ts,
        gpu_w: Some(100.0),
        cpu_w: Some(20.0),
        wall_w: None,
        total_w: Some(120.0),
        generation_w: gen,
        net_w: net,
        interval_s: 10.0,
        gpu_wh,
        cpu_wh: gpu_wh / 5.0,
        wall_wh: 0.0,
        generation_wh: gpu_wh / 2.0,
        cpu_estimated: false,
    };
    insert_sample(conn, &s).unwrap();
}

#[test]
fn summarize_counts_fresh_ranges_and_restarts() {
    let conn = mem_db();
    let now = 1_000_000;
    let start = range_start("24h", now).unwrap();
    // No row before the range: energy inside the range still counts.
    insert_at(&conn, start + 10, Some(70.0), None, 0.0);
    insert_at(&conn, start + 20, Some(70.0), None, 10.0);
    // Restart: the counter drops back and climbs to 4 Wh.
    insert_at(&conn, start + 30, Some(70.0), None, 4.0);
    let cfg = EnergyConfig::default();
    let s = summarize(&conn, &cfg, "24h", now).unwrap();
    assert!((s.gpu_kwh.unwrap() - 0.014).abs() < 1e-9);
    // No generation reading anywhere: generation and net stay unknown.
    assert!(s.generation_kwh.is_none());
    assert!(s.net_kwh.is_none());
}

#[test]
fn summarize_energy_and_cost() {
    let conn = mem_db();
    let now = 1_000_000;
    let start = range_start("24h", now).unwrap();
    // Baseline before the range plus two rows inside it.
    insert_at(&conn, start - 100, Some(70.0), Some(50.0), 1000.0);
    insert_at(&conn, start + 10, Some(70.0), Some(50.0), 1010.0);
    insert_at(&conn, start + 20, None, None, 1020.0);
    let cfg = EnergyConfig {
        cost_per_kwh: Some(0.30),
        ..Default::default()
    };
    let s = summarize(&conn, &cfg, "24h", now).unwrap();
    assert_eq!(s.samples, 2);
    // gpu_wh delta 20 Wh = 0.02 kWh; cpu 4 Wh = 0.004; generation 10 Wh.
    assert!((s.gpu_kwh.unwrap() - 0.02).abs() < 1e-9);
    assert!((s.cpu_kwh.unwrap() - 0.004).abs() < 1e-9);
    assert!((s.total_kwh.unwrap() - 0.024).abs() < 1e-9);
    assert!((s.generation_kwh.unwrap() - 0.01).abs() < 1e-9);
    assert!((s.net_kwh.unwrap() - 0.014).abs() < 1e-9);
    assert!((s.cost.unwrap() - 0.024 * 0.30).abs() < 1e-9);
    assert!((s.net_cost.unwrap() - 0.014 * 0.30).abs() < 1e-9);
    assert_eq!(s.currency, "USD");
    // Surplus: one row net 70 > threshold 0, one row net unknown.
    assert_eq!(s.surplus_seconds, 0.0);
    assert_eq!(s.surplus_share, Some(0.0));
    // Unknown range errors.
    assert!(summarize(&conn, &cfg, "9d", now).is_err());
}

#[test]
fn summarize_surplus_share() {
    let conn = mem_db();
    let now = 1_000_000;
    let start = range_start("24h", now).unwrap();
    insert_at(&conn, start + 10, Some(-10.0), Some(130.0), 1000.0);
    insert_at(&conn, start + 20, Some(80.0), Some(40.0), 1010.0);
    let cfg = EnergyConfig {
        surplus_threshold_w: 0.0,
        ..Default::default()
    };
    let s = summarize(&conn, &cfg, "24h", now).unwrap();
    assert_eq!(s.surplus_seconds, 10.0);
    assert!((s.surplus_share.unwrap() - 0.5).abs() < 1e-9);
}

#[test]
fn prune_removes_old_rows() {
    let conn = mem_db();
    let now = 1_000_000;
    insert_at(&conn, now - 40 * 86_400, None, None, 0.0);
    insert_at(&conn, now - 10, None, None, 0.0);
    let n = prune(&conn, now, 31).unwrap();
    assert_eq!(n, 1);
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM energy_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 1);
}

#[test]
fn hint_texts_and_preferred() {
    // No generation source configured.
    let cfg = EnergyConfig::default();
    let h = scheduling_hint(&cfg, None, false);
    assert_eq!(h.hint, "no generation source configured");
    assert_eq!(h.heavy_jobs_preferred, None);
    // Generation configured, surplus net.
    let cfg = EnergyConfig {
        generation: Some(GenerationConfig {
            kind: "file".into(),
            path: Some("/tmp/x".into()),
            url: None,
            unit: "w".into(),
        }),
        ..Default::default()
    };
    let s = build_sample(
        1,
        &reading(Some(10.0), None, Some(50.0)),
        WhState::default(),
        10.0,
    );
    let h = scheduling_hint(&cfg, Some(&s), false);
    assert_eq!(h.hint, "surplus window: good time for heavy jobs");
    assert_eq!(h.heavy_jobs_preferred, Some(true));
    // Generation configured, net draw above threshold.
    let s = build_sample(
        1,
        &reading(Some(200.0), None, Some(50.0)),
        WhState::default(),
        10.0,
    );
    let h = scheduling_hint(&cfg, Some(&s), false);
    assert_eq!(
        h.hint,
        "drawing more than local generation: prefer deferring heavy jobs"
    );
    assert_eq!(h.heavy_jobs_preferred, Some(false));
    // App guard defer is mentioned via the flag, hint text stays exact.
    let h = scheduling_hint(&cfg, Some(&s), true);
    assert!(h.defer_heavy_jobs);
    assert_eq!(
        h.hint,
        "drawing more than local generation: prefer deferring heavy jobs"
    );
}

#[test]
fn payload_shape_and_bad_range() {
    let conn = mem_db();
    let dir = unique_temp_dir("locaility-energy-payload");
    let now = 1_000_000;
    let cfg = EnergyConfig::default();
    let v = build_payload(&conn, &cfg, "today", now, &dir).unwrap();
    assert_eq!(v["now"], json!(now));
    assert!(v["latest"].is_null());
    assert_eq!(v["summary"]["range"], json!("today"));
    assert_eq!(v["config"]["currency"], json!("USD"));
    assert!(v["config"]["generation"].is_null());
    assert_eq!(v["hint"]["hint"], json!("no generation source configured"));
    let err = build_payload(&conn, &cfg, "9d", now, &dir);
    assert!(err.is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn insert_and_latest_roundtrip() {
    let conn = mem_db();
    assert!(latest_sample(&conn).unwrap().is_none());
    let s = build_sample(
        42,
        &reading(Some(1.5), Some(2.5), Some(0.5)),
        WhState {
            gpu_wh: 1.0,
            cpu_wh: 2.0,
            wall_wh: 0.0,
            generation_wh: 0.5,
        },
        10.0,
    );
    insert_sample(&conn, &s).unwrap();
    // Same ts replaces (latest-wins).
    let s2 = build_sample(42, &reading(Some(9.0), None, None), WhState::default(), 5.0);
    insert_sample(&conn, &s2).unwrap();
    let latest = latest_sample(&conn).unwrap().unwrap();
    assert_eq!(latest.ts, 42);
    assert_eq!(latest.gpu_w, Some(9.0));
    assert_eq!(latest.interval_s, 5.0);
    let rows = samples_in_range(&conn, 0, 100, None).unwrap();
    assert_eq!(rows.len(), 1);
    let _ = sample_before(&conn, 41).unwrap();
}

#[test]
fn today_starts_at_local_midnight() {
    let now: i64 = 1_797_667_200;
    let utc_midnight = now - now.rem_euclid(86_400);
    assert_eq!(
        local_day_start(now, Some(-5 * 3600)),
        utc_midnight + 5 * 3600
    );
    assert_eq!(
        local_day_start(now, Some(9 * 3600)),
        utc_midnight - 9 * 3600
    );
    assert_eq!(local_day_start(now, None), utc_midnight);
    // Just before local midnight still belongs to the previous local day.
    let before = utc_midnight + 5 * 3600 - 1;
    assert_eq!(
        local_day_start(before, Some(-5 * 3600)),
        utc_midnight + 5 * 3600 - 86_400
    );
}

#[test]
fn range_start_values() {
    let now = 90_000; // 25:00:00 UTC day 2 (not midnight-aligned)
                      // today starts at local midnight. Check the alignment
                      // through the pure helper with fixed offsets so the
                      // test does not depend on the system timezone or the
                      // wall clock (the live offset is read at minute
                      // precision and can change between two reads).
    for off in [0, -5 * 3600, 9 * 3600, 5 * 3600 + 1800, -3 * 3600 - 1800] {
        let today = local_day_start(now, Some(off));
        assert!(today <= now && today > now - 86_400, "offset {off}");
        assert_eq!((today + off).rem_euclid(86_400), 0, "offset {off}");
    }
    let today = range_start("today", now).unwrap();
    assert_eq!(Some(today), range_start("today", now));
    assert!(today <= now && today > now - 86_400);
    assert_eq!(range_start("24h", now), Some(now - 86_400));
    assert_eq!(range_start("7d", now), Some(now - 7 * 86_400));
    assert_eq!(range_start("30d", now), Some(now - 30 * 86_400));
    assert_eq!(range_start("nope", now), None);
}

#[test]
fn sensors_never_panic_when_missing() {
    // On a machine without the sensors these simply read None; the
    // important part is that nothing panics.
    let _ = gpu_power_w();
    let mut rapl = Rapl::default();
    let _ = rapl.read(now_epoch());
    let _ = read_sensors(&mut rapl, now_epoch());
}

#[test]
fn cpu_watt_estimate_scales_with_utilization() {
    assert!((estimate_cpu_watts(0.0, 100.0) - 15.0).abs() < 1e-9);
    assert!((estimate_cpu_watts(100.0, 100.0) - 100.0).abs() < 1e-9);
    assert!((estimate_cpu_watts(50.0, 100.0) - 57.5).abs() < 1e-9);
    // Out-of-range utilization is clamped.
    assert!((estimate_cpu_watts(250.0, 100.0) - 100.0).abs() < 1e-9);
    let cfg = EnergyConfig {
        cpu_tdp_w: Some(170.0),
        ..Default::default()
    };
    assert_eq!(cpu_budget_w(&cfg), 170.0);
}

fn gen_cfg() -> EnergyConfig {
    EnergyConfig {
        generation: Some(GenerationConfig {
            kind: "file".into(),
            path: Some("gen.txt".into()),
            url: None,
            unit: "w".into(),
        }),
        ..Default::default()
    }
}

#[test]
fn surplus_hold_waits_only_with_fresh_generation_data_and_is_capped() {
    let cfg = gen_cfg();
    let now = 10_000;
    // No surplus: hold.
    assert!(surplus_hold(
        &cfg,
        Some((now, Some(100.0), Some(50.0))),
        now,
        5.0
    ));
    // Surplus: do not hold.
    assert!(!surplus_hold(
        &cfg,
        Some((now, Some(100.0), Some(-20.0))),
        now,
        5.0
    ));
    // No generation reading: unchanged behavior.
    assert!(!surplus_hold(&cfg, Some((now, None, None)), now, 5.0));
    assert!(!surplus_hold(&cfg, None, now, 5.0));
    // Stale sample: do not hold.
    assert!(!surplus_hold(
        &cfg,
        Some((now - 1000, Some(100.0), Some(50.0))),
        now,
        5.0
    ));
    // Max-wait cap: never starve.
    assert!(!surplus_hold(
        &cfg,
        Some((now, Some(100.0), Some(50.0))),
        now,
        300.0
    ));
    // No generation source configured: unchanged behavior.
    let plain = EnergyConfig::default();
    assert!(!surplus_hold(
        &plain,
        Some((now, Some(100.0), Some(50.0))),
        now,
        5.0
    ));
    // Toggle off.
    let off = EnergyConfig {
        prefer_surplus_windows: false,
        ..gen_cfg()
    };
    assert!(!surplus_hold(
        &off,
        Some((now, Some(100.0), Some(50.0))),
        now,
        5.0
    ));
}
