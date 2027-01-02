// crates/locaility-domain/src/energy/phase2_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for Phase 2 UPS nominal/tare config, loopback NUT templates,
//! USB HID sysfs discovery, user kWh pricing API, setup float options,
//! doctor UPS health, and net-of-electricity ROI.

use std::fs;

use serde_json::{json, Value};

use super::*;
use crate::kit::test_env::unique_temp_dir;

#[test]
fn ups_nominal_watts_tare_and_serial_scrub() {
    let cfg = ups::parse_ups_config(&json!({
        "ups": {
            "enabled": true,
            "provider": "nut",
            "nominal_watts": 810.0,
            "tare_w": 45.0
        }
    }));
    assert_eq!(cfg.nominal_watts, Some(810.0));
    assert_eq!(cfg.tare_w, Some(45.0));

    // Firmware omits both ups.realpower and ups.realpower.nominal, and emits ups.serial.
    let upsc_text = "\
battery.charge: 100
battery.runtime: 1248
device.serial: CYALQ2001252
ups.serial: CYALQ2001252
ups.load: 20
ups.status: OL
";
    let reading = ups::parse_upsc_output_with_cfg(
        upsc_text,
        Some("ups@127.0.0.1"),
        cfg.nominal_watts,
        cfg.tare_w,
    )
    .expect("parsed with nominal_watts fallback");
    // 20% of 810W = 162W raw; minus 45W tare = 117W host wall draw.
    assert!((reading.wall_w.unwrap() - 162.0).abs() < 1e-6);
    assert!((reading.host_wall_w.unwrap() - 117.0).abs() < 1e-6);
    let serialized = serde_json::to_string(&reading).unwrap();
    assert!(!serialized.contains("CYALQ2001252"));
    assert!(!serialized.to_ascii_lowercase().contains("serial"));

    // Tare exceeding raw wall_w clamps host_wall_w at 0.0 (never negative).
    let clamped = ups::parse_upsc_output_with_cfg(upsc_text, None, Some(810.0), Some(300.0))
        .expect("parsed clamped");
    assert_eq!(clamped.host_wall_w, Some(0.0));
}

#[test]
fn ups_setup_renders_loopback_nut_and_detects_sysfs_cyberpower() {
    let rendered = ups_setup::render_nut_configs("ups", Some("0764"), Some(810.0))
        .expect("valid loopback NUT config");
    assert!(rendered.nut_conf.contains("MODE=standalone"));
    assert!(rendered.upsd_conf.contains("LISTEN 127.0.0.1 3493"));
    assert!(!rendered.upsd_conf.contains("0.0.0.0"));
    assert!(rendered.ups_conf.contains("[ups]"));
    assert!(rendered.ups_conf.contains("driver = usbhid-ups"));
    assert!(rendered.ups_conf.contains("vendorid = 0764"));
    assert!(rendered
        .ups_conf
        .contains("override.ups.realpower.nominal = 810"));

    // Reject option/section injection in name or vendor_id.
    assert!(ups_setup::render_nut_configs("bad]\n[evil", None, None).is_err());
    assert!(ups_setup::render_nut_configs("ups", Some("nothex"), None).is_err());

    // Fake sysfs directory with CyberPower 0764:0601 and serial that must be omitted.
    let dir = unique_temp_dir("ups-sysfs-detect");
    let dev = dir.join("10-1");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("idVendor"), "0764\n").unwrap();
    fs::write(dev.join("idProduct"), "0601\n").unwrap();
    fs::write(dev.join("manufacturer"), "CPS\n").unwrap();
    fs::write(dev.join("product"), "CST135UC\n").unwrap();
    fs::write(dev.join("serial"), "TESTSERIAL0001\n").unwrap();

    let found = ups_setup::detect_usb_ups_in_sysfs(&dir);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].vendor_id, "0764");
    assert_eq!(found[0].product_id, "0601");
    assert_eq!(found[0].vendor_label, "CyberPower");
    let found_json = serde_json::to_string(&found).unwrap();
    assert!(!found_json.contains("TESTSERIAL0001"));

    // Reject negative or non-finite --tare-w in ups CLI even in dry-run/render mode.
    let rc_neg = ups_setup::cmd_energy_ups(
        &[
            "render".to_string(),
            "--tare-w".to_string(),
            "-10".to_string(),
        ],
        &dir,
    );
    assert_eq!(rc_neg, 2, "negative --tare-w must exit 2");
    let rc_nan = ups_setup::cmd_energy_ups(
        &[
            "render".to_string(),
            "--tare-w".to_string(),
            "NaN".to_string(),
        ],
        &dir,
    );
    assert_eq!(rc_nan, 2, "NaN --tare-w must exit 2");
    let rc_render_apply =
        ups_setup::cmd_energy_ups(&["render".to_string(), "--apply".to_string()], &dir);
    assert_eq!(rc_render_apply, 2, "render --apply must exit 2");

    // Non-object energy/ups config values must heal cleanly without IndexMut panic.
    let mut malformed = json!({"energy": true});
    config_api::apply_patch_to_value(
        &mut malformed,
        &config_api::EnergyConfigPatch {
            ups_enabled: Some(true),
            ups_provider: Some("nut".to_string()),
            ups_target: Some("ups@127.0.0.1".to_string()),
            ..Default::default()
        },
    )
    .expect("heals non-object energy without panic");
    assert_eq!(malformed["energy"]["ups"]["provider"], "nut");
    assert_eq!(malformed["energy"]["ups"]["target"], "ups@127.0.0.1");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn energy_config_patch_validates_and_persists_kwh_rate() {
    let dir = unique_temp_dir("energy-cfg-api");
    fs::create_dir_all(&dir).unwrap();
    let patch = config_api::EnergyConfigPatch {
        cost_per_kwh: Some(0.145),
        currency: Some("usd".to_string()),
        tare_w: Some(38.0),
        nominal_watts: Some(810.0),
        ups_enabled: Some(true),
        clear_cost: false,
        ..Default::default()
    };
    config_api::apply_patch_to_state(&dir, &patch).expect("valid patch persists");
    let loaded = load_config(Some(&dir.join("config.json")));
    assert_eq!(loaded.cost_per_kwh, Some(0.145));
    assert_eq!(loaded.currency, "USD");
    assert_eq!(loaded.ups.tare_w, Some(38.0));
    assert_eq!(loaded.ups.nominal_watts, Some(810.0));
    assert!(loaded.ups.enabled);

    // Even before ups.enabled is turned on, config_summary_json must surface saved tare_w
    // so the /dashboard Energy card input round-trips user tare edits across reloads.
    let disabled_tare = EnergyConfig {
        ups: ups::UpsConfig {
            enabled: false,
            tare_w: Some(35.0),
            ..Default::default()
        },
        ..Default::default()
    };
    let summary = report::config_summary_json(&disabled_tare);
    assert_eq!(summary["ups"]["enabled"], false);
    assert_eq!(summary["ups"]["tare_w"], 35.0);

    // Reject out-of-range values and non-ISO currency strings.
    assert!(
        config_api::validate_energy_patch(&config_api::EnergyConfigPatch {
            cost_per_kwh: Some(-0.01),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        config_api::validate_energy_patch(&config_api::EnergyConfigPatch {
            currency: Some("US$".to_string()),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        config_api::validate_energy_patch(&config_api::EnergyConfigPatch {
            nominal_watts: Some(0.0),
            ..Default::default()
        })
        .is_err()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn setup_float_option_and_net_after_power_roi() {
    let mut raw_cfg = json!({});
    let v = crate::setup::options::apply_option_setting(&mut raw_cfg, "cost_per_kwh", "0.16")
        .expect("float option accepted");
    assert_eq!(v, json!(0.16));
    assert_eq!(raw_cfg.pointer("/energy/cost_per_kwh"), Some(&json!(0.16)));
    assert!(
        crate::setup::options::apply_option_setting(&mut raw_cfg, "cost_per_kwh", "-1").is_err()
    );
    assert!(
        crate::setup::options::apply_option_setting(&mut raw_cfg, "cost_per_kwh", "NaN").is_err()
    );

    // Net-of-electricity ROI calculation in UsageDb report.
    let dir = unique_temp_dir("usage-net-power-roi");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "energy": {
                "enabled": true,
                "cost_per_kwh": 0.20,
                "currency": "USD",
                "ups": { "enabled": true, "tare_w": 50.0 }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let db = crate::usage::UsageDb::new(&dir).unwrap();
    {
        let conn = db.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_epoch();
        // 2 hours (7200s) covering 500 Wh total wall_wh; tare 50W * 2h = 100 Wh -> 400 Wh = 0.4 kWh * $0.20 = $0.08.
        insert_sample(
            &conn,
            &EnergySample {
                ts: now - 7200,
                gpu_w: Some(150.0),
                cpu_w: Some(50.0),
                total_w: Some(200.0),
                generation_w: None,
                net_w: None,
                interval_s: 10.0,
                gpu_wh: 0.0,
                cpu_wh: 0.0,
                generation_wh: 0.0,
                cpu_estimated: false,
                wall_w: Some(250.0),
                wall_wh: 0.0,
            },
        )
        .unwrap();
        insert_sample(
            &conn,
            &EnergySample {
                ts: now - 10,
                gpu_w: Some(150.0),
                cpu_w: Some(50.0),
                total_w: Some(200.0),
                generation_w: None,
                net_w: None,
                interval_s: 7190.0,
                gpu_wh: 400.0,
                cpu_wh: 100.0,
                generation_wh: 0.0,
                cpu_estimated: false,
                wall_w: Some(250.0),
                wall_wh: 500.0,
            },
        )
        .unwrap();
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rep: Value = rt.block_on(db.report_with_rates(None, "model", 3.0, 15.0));
    let elec = rep["est_electricity_cost_usd"]
        .as_f64()
        .expect("electricity cost emitted");
    assert!((elec - 0.08).abs() < 0.002, "expected ~0.08, got {elec}");
    assert!(rep.get("est_net_after_power_usd").is_some());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ups_setup_handles_nut_group_systemd_boot_wait_handshake_and_detect_hints() {
    use std::time::Duration;

    // 1. Group ownership before 0640 prevents root:root Permission denied for nut daemon user.
    let with_group = ups_setup::nut_permission_commands(true);
    assert_eq!(
        with_group[0],
        vec![
            "chgrp",
            "nut",
            "/etc/nut/nut.conf",
            "/etc/nut/ups.conf",
            "/etc/nut/upsd.conf"
        ]
    );
    assert_eq!(
        with_group[1],
        vec![
            "chmod",
            "0640",
            "/etc/nut/nut.conf",
            "/etc/nut/ups.conf",
            "/etc/nut/upsd.conf"
        ]
    );
    let without_group = ups_setup::nut_permission_commands(false);
    assert_eq!(
        without_group,
        vec![vec![
            "chmod",
            "0644",
            "/etc/nut/nut.conf",
            "/etc/nut/ups.conf",
            "/etc/nut/upsd.conf"
        ]]
    );

    // 2. Arch / NUT 2.8.x systemd sequence enables units, wires multi-user.target boot wants,
    // and restarts enumerator + driver target + server without pulling nut-monitor.service.
    let sys_cmds = ups_setup::nut_systemd_commands();
    assert_eq!(sys_cmds.len(), 3);
    assert_eq!(
        sys_cmds[0],
        vec![
            "systemctl",
            "enable",
            "--now",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ]
    );
    assert_eq!(
        sys_cmds[1],
        vec![
            "systemctl",
            "add-wants",
            "multi-user.target",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ]
    );
    assert_eq!(
        sys_cmds[2],
        vec![
            "systemctl",
            "restart",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ]
    );

    // 3. Initial USB HID handshake ('WAIT' / Unknown without watts) polls until OL + watts ready.
    let mut attempts = 0usize;
    let ready = ups_setup::wait_for_nut_ready_with(
        Duration::from_millis(80),
        Duration::from_millis(5),
        || {
            attempts += 1;
            if attempts < 3 {
                None
            } else {
                ups::parse_upsc_output("ups.status: OL\nups.realpower: 443\n", None)
            }
        },
    );
    assert!(ready);
    assert_eq!(attempts, 3);

    let timed_out = ups_setup::wait_for_nut_ready_with(
        Duration::from_millis(20),
        Duration::from_millis(5),
        || ups::parse_upsc_output("WAIT\n", None),
    );
    assert!(!timed_out);

    // 4. Bare 'detect' hint guides unconfigured / upower hosts to 'setup --apply' and confirms NUT when active.
    let dir = unique_temp_dir("ups-detect-hint");
    let unconfigured_hint = ups_setup::detect_next_step_hint(&dir);
    assert!(
        unconfigured_hint.contains("locaility energy ups setup")
            && unconfigured_hint.contains("--apply"),
        "got: {unconfigured_hint}"
    );
    fs::write(
        dir.join("config.json"),
        r#"{"energy":{"ups":{"enabled":true,"provider":"nut","target":"ups@127.0.0.1"}}}"#,
    )
    .unwrap();
    let active_hint = ups_setup::detect_next_step_hint(&dir);
    assert!(active_hint.contains("ups@127.0.0.1"), "got: {active_hint}");
    let _ = fs::remove_dir_all(&dir);
}
