// crates/locaility-domain/src/energy/ups_setup.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! USB HID UPS hardware discovery and loopback-only NUT (`usbhid-ups` + `upsd`
//! on `127.0.0.1:3493`) configuration renderer and interactive setup helper.
//!
//! Security & privacy invariants:
//! - Never reads, logs, or emits USB/HID/UPS serial numbers.
//! - Rendered `upsd.conf` binds exclusively to `127.0.0.1 3493` (never LAN).
//! - Defaults to read-only dry-run output; system writes require interactive
//!   TTY `--apply` with explicit user confirmation.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;

use super::config_api::{apply_patch_to_state, EnergyConfigPatch};
use super::ups::{UpsConfig, UpsPowerState, UpsReading};
use crate::cli_kit::take_opt_val;

const KNOWN_UPS_VENDORS: &[(&str, &str)] = &[
    ("0764", "CyberPower"),
    ("051d", "APC"),
    ("0463", "Eaton"),
    ("09ae", "Tripp Lite"),
];

const USAGE_UPS: &str = "usage: locaility energy ups [detect | render | setup] [options]

Commands:
  detect [--json]                     detect connected USB HID UPS units (no serials)
  render [options] [--json]           render loopback-only /etc/nut config templates
  setup [options] [--apply] [--json]  preview (or interactively apply) loopback NUT setup

Options:
  --name NAME            NUT UPS section name (default: ups)
  --vendor HEX4          4-digit USB vendor ID filter (e.g. 0764 for CyberPower)
  --nominal-watts WATTS  UPS real-power nameplate rating fallback (e.g. 810)
  --tare-w WATTS         static non-PC load sharing the UPS in watts (default: 0)
  --apply                interactively configure loopback NUT via sudo and enable energy.ups
  --json                 emit machine-readable JSON
  -h, --help             show this help";

/// Sanitized USB HID UPS summary (deliberately omits device serial numbers).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetectedUsbUps {
    pub vendor_id: String,
    pub product_id: String,
    pub vendor_label: String,
    pub product_name: String,
}

/// Rendered loopback-only `/etc/nut/` file contents.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NutConfigs {
    pub nut_conf: String,
    pub ups_conf: String,
    pub upsd_conf: String,
}

fn clean_sysfs_field(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Scan a Linux sysfs USB devices directory (typically `/sys/bus/usb/devices`)
/// for known USB HID UPS vendor IDs without reading `serial`.
pub fn detect_usb_ups_in_sysfs(sysfs_usb_dir: &Path) -> Vec<DetectedUsbUps> {
    let Ok(entries) = fs::read_dir(sysfs_usb_dir) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
    names.sort_by_key(|e| e.file_name());
    let mut out = Vec::new();
    for ent in names {
        let dir = ent.path();
        let Some(vid) = clean_sysfs_field(&dir.join("idVendor")).map(|s| s.to_ascii_lowercase())
        else {
            continue;
        };
        let Some(&(_, label)) = KNOWN_UPS_VENDORS.iter().find(|(v, _)| *v == vid) else {
            continue;
        };
        let pid = clean_sysfs_field(&dir.join("idProduct"))
            .unwrap_or_else(|| "0000".to_string())
            .to_ascii_lowercase();
        let product_name =
            clean_sysfs_field(&dir.join("product")).unwrap_or_else(|| format!("{label} USB UPS"));
        out.push(DetectedUsbUps {
            vendor_id: vid,
            product_id: pid,
            vendor_label: label.to_string(),
            product_name,
        });
    }
    out
}

pub fn detect_local_usb_ups() -> Vec<DetectedUsbUps> {
    detect_usb_ups_in_sysfs(Path::new("/sys/bus/usb/devices"))
}

fn validate_ups_name(name: &str) -> Result<String, String> {
    let s = name.trim();
    if s.is_empty() || s.len() > 64 {
        return Err("NUT UPS name must be 1..=64 characters".to_string());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("NUT UPS name must contain only [A-Za-z0-9_-]".to_string());
    }
    Ok(s.to_string())
}

fn validate_vendor_id(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("USB vendor ID must be 4 hex digits (for example 0764)".to_string());
    }
    Ok(s)
}

/// Render minimal standalone loopback-only NUT files (`127.0.0.1:3493` only).
pub fn render_nut_configs(
    name: &str,
    vendor_id: Option<&str>,
    nominal_watts: Option<f64>,
) -> Result<NutConfigs, String> {
    let ups_name = validate_ups_name(name)?;
    let vid = match vendor_id {
        Some(v) if !v.trim().is_empty() => Some(validate_vendor_id(v)?),
        _ => None,
    };
    if let Some(w) = nominal_watts {
        if !w.is_finite() || !(1.0..=20_000.0).contains(&w) {
            return Err("nominal_watts must be between 1 and 20000 W".to_string());
        }
    }

    let nut_conf = "MODE=standalone\n".to_string();
    let upsd_conf = "LISTEN 127.0.0.1 3493\n".to_string();
    let mut ups_conf = format!("[{ups_name}]\n  driver = usbhid-ups\n  port = auto\n");
    if let Some(v) = vid {
        ups_conf.push_str(&format!("  vendorid = {v}\n"));
    }
    if let Some(w) = nominal_watts {
        ups_conf.push_str(&format!("  override.ups.realpower.nominal = {:.0}\n", w));
    }
    Ok(NutConfigs {
        nut_conf,
        ups_conf,
        upsd_conf,
    })
}

fn nut_installed() -> bool {
    Command::new("upsc").arg("-V").output().is_ok()
}

pub fn nut_group_exists() -> bool {
    if Command::new("getent")
        .args(["group", "nut"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return true;
    }
    fs::read_to_string("/etc/group")
        .map(|g| g.lines().any(|line| line.starts_with("nut:")))
        .unwrap_or(false)
}

/// Ownership and mode commands for `/etc/nut/{nut.conf,ups.conf,upsd.conf}`.
/// NUT daemons (`upsd`, `usbhid-ups`) drop privileges to `nut:nut` before
/// reading config files, so `0640` requires `chgrp nut` first.
pub fn nut_permission_commands(has_nut_group: bool) -> Vec<Vec<&'static str>> {
    if has_nut_group {
        vec![
            vec![
                "chgrp",
                "nut",
                "/etc/nut/nut.conf",
                "/etc/nut/ups.conf",
                "/etc/nut/upsd.conf",
            ],
            vec![
                "chmod",
                "0640",
                "/etc/nut/nut.conf",
                "/etc/nut/ups.conf",
                "/etc/nut/upsd.conf",
            ],
        ]
    } else {
        vec![vec![
            "chmod",
            "0644",
            "/etc/nut/nut.conf",
            "/etc/nut/ups.conf",
            "/etc/nut/upsd.conf",
        ]]
    }
}

/// Systemd activation sequence for NUT 2.8.x: enables units, adds
/// `multi-user.target` boot persistence (since `nut-server.service` declares
/// `WantedBy=nut.target`), and restarts enumerator + driver target + server
/// without pulling in unconfigured `nut-monitor.service`.
pub fn nut_systemd_commands() -> Vec<Vec<&'static str>> {
    vec![
        vec![
            "systemctl",
            "enable",
            "--now",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ],
        vec![
            "systemctl",
            "add-wants",
            "multi-user.target",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ],
        vec![
            "systemctl",
            "restart",
            "nut-driver-enumerator.service",
            "nut-driver.target",
            "nut-server.service",
        ],
    ]
}

/// Bounded wait for `usbhid-ups` + `upsd` to finish their initial ~2-3s USB HID
/// handshake (`upsc` returns `WAIT` until the first HID report completes).
pub fn wait_for_nut_ready_with<F>(
    timeout: Duration,
    poll_interval: Duration,
    mut poll_fn: F,
) -> bool
where
    F: FnMut() -> Option<UpsReading>,
{
    let start = Instant::now();
    loop {
        if let Some(r) = poll_fn() {
            if r.wall_w.is_some() || r.state != UpsPowerState::Unknown {
                return true;
            }
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return false;
        }
        thread::sleep((timeout - elapsed).min(poll_interval));
    }
}

/// Actionable follow-up line printed after `locaility energy ups` (`detect`).
pub fn detect_next_step_hint(state_dir: &Path) -> String {
    let cfg_file = state_dir.join("config.json");
    if cfg_file.is_file() {
        let ecfg = super::load_config(Some(&cfg_file));
        if ecfg.ups.enabled && ecfg.ups.provider == "nut" {
            let tgt = ecfg
                .ups
                .target
                .unwrap_or_else(|| "ups@127.0.0.1".to_string());
            return format!("Loopback NUT target enabled: {tgt}");
        }
    }
    "Next: locaility energy ups setup --nominal-watts <WATTS> --apply  (omit --apply for dry-run preview)"
        .to_string()
}

pub fn cmd_energy_ups(argv: &[String], state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE_UPS}");
        return 0;
    }
    let (sub, rest): (&str, &[String]) = match argv.first().map(String::as_str) {
        Some("detect") => ("detect", &argv[1..]),
        Some("render") => ("render", &argv[1..]),
        Some("setup") => ("setup", &argv[1..]),
        Some(s) if s.starts_with('-') => ("detect", argv),
        None => ("detect", argv),
        Some(other) => {
            eprintln!("locaility energy ups: unknown subcommand '{other}'\n{USAGE_UPS}");
            return 2;
        }
    };

    let mut name = "ups".to_string();
    let mut vendor: Option<String> = None;
    let mut nominal_watts: Option<f64> = None;
    let mut tare_w: Option<f64> = None;
    let mut apply = false;
    let mut json_out = false;

    let mut i = 0;
    while i < rest.len() {
        let (k, inline) = rest[i]
            .split_once('=')
            .map_or((rest[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--name" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => name = v,
                Err(e) => {
                    eprintln!("locaility energy ups: {e}");
                    return 2;
                }
            },
            "--vendor" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => vendor = Some(v),
                Err(e) => {
                    eprintln!("locaility energy ups: {e}");
                    return 2;
                }
            },
            "--nominal-watts" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => match v.parse::<f64>() {
                    Ok(n) if n.is_finite() && (1.0..=20_000.0).contains(&n) => {
                        nominal_watts = Some(n)
                    }
                    _ => {
                        eprintln!(
                            "locaility energy ups: --nominal-watts must be a finite number in 1..=20000"
                        );
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility energy ups: {e}");
                    return 2;
                }
            },
            "--tare-w" => match take_opt_val(rest, &mut i, inline, k) {
                Ok(v) => match v.parse::<f64>() {
                    Ok(n) if n.is_finite() && (0.0..=5_000.0).contains(&n) => tare_w = Some(n),
                    _ => {
                        eprintln!(
                            "locaility energy ups: --tare-w must be a finite number in 0..=5000"
                        );
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility energy ups: {e}");
                    return 2;
                }
            },
            "--apply" => {
                if sub != "setup" {
                    eprintln!("locaility energy ups: --apply is only valid with 'setup'");
                    return 2;
                }
                apply = true;
            }
            "--json" => json_out = true,
            other => {
                eprintln!("locaility energy ups: unknown option '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let detected = detect_local_usb_ups();
    if sub == "detect" {
        let nut_ok = nut_installed();
        let next_step = detect_next_step_hint(state_dir);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "detected": detected,
                    "nut_installed": nut_ok,
                    "next_step": next_step,
                }))
                .unwrap_or_default()
            );
        } else if detected.is_empty() {
            println!("No USB HID UPS detected on /sys/bus/usb/devices (nut installed: {nut_ok}).");
        } else {
            for d in &detected {
                println!(
                    "Detected {} USB UPS {}:{} ({}) | nut installed: {nut_ok}",
                    d.vendor_label, d.vendor_id, d.product_id, d.product_name
                );
            }
            println!("{next_step}");
        }
        return 0;
    }

    let eff_vendor = vendor.or_else(|| detected.first().map(|d| d.vendor_id.clone()));
    let rendered = match render_nut_configs(&name, eff_vendor.as_deref(), nominal_watts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility energy ups: {e}");
            return 2;
        }
    };
    let target = format!("{name}@127.0.0.1");

    if sub == "render" || !apply {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "detected": detected,
                    "nut_installed": nut_installed(),
                    "target": target,
                    "files": {
                        "/etc/nut/nut.conf": rendered.nut_conf,
                        "/etc/nut/ups.conf": rendered.ups_conf,
                        "/etc/nut/upsd.conf": rendered.upsd_conf,
                    },
                    "commands": [
                        "sudo pacman -S --needed nut  # or: sudo apt install nut",
                        "sudo chgrp nut /etc/nut/nut.conf /etc/nut/ups.conf /etc/nut/upsd.conf && sudo chmod 0640 /etc/nut/nut.conf /etc/nut/ups.conf /etc/nut/upsd.conf",
                        "sudo systemctl enable --now nut-driver-enumerator.service nut-driver.target nut-server.service",
                        "sudo systemctl add-wants multi-user.target nut-driver-enumerator.service nut-driver.target nut-server.service",
                        "sudo systemctl restart nut-driver-enumerator.service nut-driver.target nut-server.service",
                        format!("upsc {target}")
                    ],
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Loopback NUT configuration preview (dry run; pass 'setup --apply' to apply interactively):");
            println!(
                "--- /etc/nut/nut.conf ---\n{}",
                rendered.nut_conf.trim_end()
            );
            println!(
                "--- /etc/nut/ups.conf ---\n{}",
                rendered.ups_conf.trim_end()
            );
            println!(
                "--- /etc/nut/upsd.conf ---\n{}",
                rendered.upsd_conf.trim_end()
            );
            println!("\nSystem setup commands:");
            println!("  sudo pacman -S --needed nut   # Debian/Ubuntu: sudo apt install nut");
            println!("  sudo chgrp nut /etc/nut/nut.conf /etc/nut/ups.conf /etc/nut/upsd.conf && sudo chmod 0640 /etc/nut/nut.conf /etc/nut/ups.conf /etc/nut/upsd.conf");
            println!(
                "  sudo systemctl enable --now nut-driver-enumerator.service nut-driver.target nut-server.service"
            );
            println!(
                "  sudo systemctl add-wants multi-user.target nut-driver-enumerator.service nut-driver.target nut-server.service"
            );
            println!(
                "  sudo systemctl restart nut-driver-enumerator.service nut-driver.target nut-server.service"
            );
            println!("  upsc {target}");
        }
        return 0;
    }

    if !io::stdin().is_terminal() {
        eprintln!("locaility energy ups: --apply requires an interactive terminal");
        return 2;
    }
    print!("Configure loopback-only NUT (/etc/nut, 127.0.0.1:3493) via sudo and enable energy.ups? [y/N]: ");
    let _ = io::stdout().flush();
    let mut ans = String::new();
    let _ = io::stdin().read_line(&mut ans);
    if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        println!("Cancelled.");
        return 0;
    }

    if !Command::new("sudo")
        .arg("-v")
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("locaility energy ups: sudo authentication failed");
        return 1;
    }

    if !nut_installed() && Path::new("/usr/bin/pacman").exists() {
        let st = Command::new("sudo")
            .args(["pacman", "-S", "--needed", "nut"])
            .status();
        if !st.is_ok_and(|s| s.success()) {
            eprintln!("locaility energy ups: failed to install 'nut' package");
            return 1;
        }
    }

    if !Command::new("sudo")
        .args(["mkdir", "-p", "/etc/nut"])
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("locaility energy ups: failed to create /etc/nut");
        return 1;
    }

    for (dest, content) in [
        ("/etc/nut/nut.conf", rendered.nut_conf.as_str()),
        ("/etc/nut/ups.conf", rendered.ups_conf.as_str()),
        ("/etc/nut/upsd.conf", rendered.upsd_conf.as_str()),
    ] {
        if Path::new(dest).exists() {
            let bak = format!("{dest}.locaility-bak");
            let _ = Command::new("sudo").args(["cp", "-a", dest, &bak]).status();
        }
        let tmp_dest = format!("{dest}.locaility.tmp");
        let mut child = match Command::new("sudo")
            .args(["tee", &tmp_dest])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("locaility energy ups: failed to spawn sudo tee {tmp_dest}: {e}");
                return 1;
            }
        };
        let write_ok = child.stdin.take().is_some_and(|mut stdin| {
            stdin.write_all(content.as_bytes()).is_ok() && stdin.flush().is_ok()
        });
        if !write_ok || !child.wait().is_ok_and(|s| s.success()) {
            eprintln!("locaility energy ups: failed writing {tmp_dest}");
            return 1;
        }
        if !Command::new("sudo")
            .args(["mv", "-f", &tmp_dest, dest])
            .status()
            .is_ok_and(|s| s.success())
        {
            eprintln!("locaility energy ups: failed installing {dest}");
            return 1;
        }
    }
    for perm_cmd in nut_permission_commands(nut_group_exists()) {
        if !Command::new("sudo")
            .args(&perm_cmd)
            .status()
            .is_ok_and(|s| s.success())
        {
            eprintln!(
                "locaility energy ups: warning: '{}' on /etc/nut/*.conf returned non-zero",
                perm_cmd.join(" ")
            );
        }
    }
    let sys_cmds = nut_systemd_commands();
    let mut last_systemd_ok = true;
    for sys_cmd in &sys_cmds {
        last_systemd_ok = Command::new("sudo")
            .args(sys_cmd)
            .status()
            .is_ok_and(|s| s.success());
    }
    if !last_systemd_ok {
        eprintln!(
            "locaility energy ups: warning: systemctl activation of NUT units returned non-zero; verify NUT service units manually"
        );
    }

    let patch = EnergyConfigPatch {
        ups_enabled: Some(true),
        ups_provider: Some("nut".to_string()),
        ups_target: Some(target.clone()),
        nominal_watts,
        tare_w,
        ..Default::default()
    };
    if let Err(e) = apply_patch_to_state(state_dir, &patch) {
        eprintln!("locaility energy ups: {e}");
        return 1;
    }

    let probe_cfg = UpsConfig {
        enabled: true,
        provider: "nut".to_string(),
        target: Some(target.clone()),
        nominal_watts,
        tare_w,
        ..Default::default()
    };
    let ready = wait_for_nut_ready_with(Duration::from_secs(6), Duration::from_millis(250), || {
        super::read_ups(&probe_cfg)
    });
    if ready {
        println!("Enabled loopback NUT target '{target}' in config.json (NUT handshake ready).");
    } else {
        println!(
            "Enabled loopback NUT target '{target}' in config.json (driver still initializing; re-check with: locaility doctor)."
        );
    }
    0
}
