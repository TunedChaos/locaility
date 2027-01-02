// crates/locaility-domain/src/energy/ups_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline unit tests for UPS telemetry parsing and on-battery gating (issue #65).

use serde_json::json;

use super::*;

#[test]
fn parse_ups_config_defaults_and_clamps() {
    let def = parse_ups_config(&json!({}));
    assert!(!def.enabled);
    assert_eq!(def.provider, "auto");
    assert!(def.unload_on_battery);
    assert_eq!(def.on_battery_grace_s, 8);
    assert_eq!(def.resume_min_battery_pct, None);
    assert_eq!(def.low_battery_pct, 20.0);

    let custom = parse_ups_config(&json!({
        "ups": {
            "enabled": true,
            "provider": "NUT",
            "target": "cyberpower@localhost",
            "unload_on_battery": true,
            "on_battery_grace_s": 99999,
            "resume_min_battery_pct": 120.0,
            "low_battery_pct": -5.0
        }
    }));
    assert!(custom.enabled);
    assert_eq!(custom.provider, "nut");
    assert_eq!(custom.target.as_deref(), Some("cyberpower@localhost"));
    assert_eq!(custom.on_battery_grace_s, 3600);
    assert_eq!(custom.resume_min_battery_pct, Some(100.0));
    assert_eq!(custom.low_battery_pct, 0.0);
}

#[test]
fn parse_upsc_realpower_and_nominal_fallback() {
    let direct = "\
battery.charge: 100
battery.runtime: 2400
ups.load: 35
ups.realpower: 284.5
ups.realpower.nominal: 900
ups.status: OL CHRG
";
    let r = parse_upsc_output(direct, Some("ups@localhost")).expect("parsed");
    assert_eq!(r.provider, "nut");
    assert_eq!(r.state, UpsPowerState::Online);
    assert!(!r.low_battery);
    assert_eq!(r.wall_w, Some(284.5));
    assert_eq!(r.battery_pct, Some(100.0));
    assert_eq!(r.load_pct, Some(35.0));
    assert_eq!(r.runtime_s, Some(2400));

    // When ups.realpower is absent, derive wall watts from load * nominal.
    let fallback = "\
battery.charge: 78
battery.runtime: 960
ups.load: 40
ups.realpower.nominal: 800
ups.status: OB DISCHRG LB
";
    let r2 = parse_upsc_output(fallback, None).expect("parsed fallback");
    assert_eq!(r2.state, UpsPowerState::OnBattery);
    assert!(r2.low_battery);
    assert!((r2.wall_w.unwrap() - 320.0).abs() < 1e-6);
    assert_eq!(r2.battery_pct, Some(78.0));
    assert_eq!(r2.runtime_s, Some(960));
}

#[test]
fn parse_upower_discharging_and_charging_durations() {
    let discharging = "\
  native-path:          hiddev0
  state:                discharging
  time to empty:        18.5 minutes
  percentage:           64%
  energy-rate:          212.4 W
";
    let r = parse_upower_output(
        discharging,
        Some("/org/freedesktop/UPower/devices/ups_hiddev0"),
    )
    .expect("parsed upower");
    assert_eq!(r.provider, "upower");
    assert_eq!(r.state, UpsPowerState::OnBattery);
    assert_eq!(r.wall_w, Some(212.4));
    assert_eq!(r.battery_pct, Some(64.0));
    assert_eq!(r.runtime_s, Some(1110));

    let hours = "\
  state:                fully-charged
  time to empty:        1.5 hours
  percentage:           100%
  energy-rate:          95 W
";
    let r2 = parse_upower_output(hours, None).expect("parsed online");
    assert_eq!(r2.state, UpsPowerState::Online);
    assert_eq!(r2.wall_w, Some(95.0));
    assert_eq!(r2.runtime_s, Some(5400));
}

#[test]
fn tracker_ignores_short_sag_within_grace_window() {
    let cfg = UpsConfig {
        enabled: true,
        on_battery_grace_s: 10,
        ..UpsConfig::default()
    };
    let mut tracker = UpsTracker::default();
    let ob = UpsReading {
        state: UpsPowerState::OnBattery,
        battery_pct: Some(95.0),
        ..UpsReading::default()
    };
    let ol = UpsReading {
        state: UpsPowerState::Online,
        battery_pct: Some(96.0),
        ..UpsReading::default()
    };

    assert_eq!(tracker.update(&cfg, Some(&ob), 100), UpsTransition::None);
    assert_eq!(tracker.update(&cfg, Some(&ob), 105), UpsTransition::None);
    assert!(!tracker.is_on_battery_active());
    assert!(tracker.block_reason(&cfg).is_none());

    // Line power returns before grace expires: timer resets cleanly.
    assert_eq!(tracker.update(&cfg, Some(&ol), 108), UpsTransition::None);
    assert!(!tracker.is_on_battery_active());

    // A later outage starts a fresh grace countdown.
    assert_eq!(tracker.update(&cfg, Some(&ob), 200), UpsTransition::None);
    assert_eq!(tracker.update(&cfg, Some(&ob), 209), UpsTransition::None);
    match tracker.update(&cfg, Some(&ob), 210) {
        UpsTransition::EnteredBattery { immediate, .. } => assert!(!immediate),
        other => panic!("expected EnteredBattery, got {other:?}"),
    }
    assert!(tracker.is_on_battery_active());
    assert!(tracker.block_reason(&cfg).is_some());
}

#[test]
fn tracker_triggers_immediate_unload_on_low_battery_and_gates_resume() {
    let cfg = UpsConfig {
        enabled: true,
        on_battery_grace_s: 30,
        low_battery_pct: 25.0,
        resume_min_battery_pct: Some(50.0),
        ..UpsConfig::default()
    };
    let mut tracker = UpsTracker::default();
    let lb = UpsReading {
        state: UpsPowerState::OnBattery,
        low_battery: true,
        battery_pct: Some(18.0),
        ..UpsReading::default()
    };
    match tracker.update(&cfg, Some(&lb), 1000) {
        UpsTransition::EnteredBattery { immediate, .. } => assert!(immediate),
        other => panic!("expected immediate EnteredBattery, got {other:?}"),
    }
    assert!(tracker.is_on_battery_active());
    assert!(tracker.last_reading().is_some());

    // Line power returns at 35% (< 50% resume_min_battery_pct): stay gated.
    let ol_low = UpsReading {
        state: UpsPowerState::Online,
        battery_pct: Some(35.0),
        ..UpsReading::default()
    };
    assert_eq!(
        tracker.update(&cfg, Some(&ol_low), 1020),
        UpsTransition::None
    );
    assert!(tracker.is_on_battery_active());
    assert!(tracker.block_reason(&cfg).unwrap().contains("recharging"));

    // Once charge crosses 50%, resume online cleanly.
    let ol_ready = UpsReading {
        state: UpsPowerState::Online,
        battery_pct: Some(55.0),
        ..UpsReading::default()
    };
    match tracker.update(&cfg, Some(&ol_ready), 1060) {
        UpsTransition::RestoredOnline { .. } => {}
        other => panic!("expected RestoredOnline, got {other:?}"),
    }
    assert!(!tracker.is_on_battery_active());
    assert!(tracker.block_reason(&cfg).is_none());
}

#[test]
fn snapshot_publish_and_clear_roundtrip() {
    clear_ups_snapshot();
    assert!(ups_load_block_reason().is_none());
    publish_ups_snapshot(
        Some(UpsReading {
            state: UpsPowerState::OnBattery,
            wall_w: Some(180.0),
            ..UpsReading::default()
        }),
        true,
        Some("UPS on battery".to_string()),
        1234,
    );
    assert_eq!(ups_load_block_reason().as_deref(), Some("UPS on battery"));
    let snap = latest_ups_snapshot();
    assert!(snap.on_battery_active);
    assert_eq!(snap.updated_ts, 1234);
    clear_ups_snapshot();
    assert!(ups_load_block_reason().is_none());
}
