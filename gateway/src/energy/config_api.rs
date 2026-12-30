// gateway/src/energy/config_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-user electricity tariff (`cost_per_kwh`, `currency`) and UPS calibration
//! (`tare_w`, `nominal_watts`, `ups.enabled`) updater for CLI (`locaility energy set`)
//! and dashboard (`POST /admin/energy`).

use std::fs;
use std::path::Path;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{json, Value};

use super::{gateway_config_path, load_config};
use crate::cli_kit::take_opt_val;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::kit;
use crate::state::AppState;

const USAGE_SET: &str = "usage: locaility energy set [options]

Options:
  --cost-per-kwh RATE    electricity rate per kWh (0..=10, e.g. 0.16)
  --clear-cost           clear configured electricity rate
  --currency CODE        3-letter ISO currency code (e.g. USD, CAD, EUR)
  --tare-w WATTS         static non-PC load sharing the UPS in watts (0..=5000)
  --nominal-watts WATTS  UPS real-power nameplate rating fallback (1..=20000)
  --ups-enabled BOOL     enable or disable energy.ups (true|false)
  --json                 emit updated config JSON
  -h, --help             show this help";

const MAX_ENERGY_BODY_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Default, Serialize)]
pub struct EnergyConfigPatch {
    pub cost_per_kwh: Option<f64>,
    pub currency: Option<String>,
    pub tare_w: Option<f64>,
    pub nominal_watts: Option<f64>,
    pub ups_enabled: Option<bool>,
    pub ups_provider: Option<String>,
    pub ups_target: Option<String>,
    pub clear_cost: bool,
}

pub fn parse_energy_patch_value(val: &Value) -> Result<EnergyConfigPatch, String> {
    let obj = val
        .as_object()
        .ok_or("request body must be a JSON object")?;
    let mut patch = EnergyConfigPatch::default();
    for (key, v) in obj {
        match key.as_str() {
            "cost_per_kwh" => {
                if !v.is_null() {
                    patch.cost_per_kwh = Some(
                        v.as_f64()
                            .ok_or_else(|| format!("cost_per_kwh must be a number, got {v}"))?,
                    );
                }
            }
            "currency" => {
                if !v.is_null() {
                    patch.currency = Some(
                        v.as_str()
                            .ok_or_else(|| format!("currency must be a string, got {v}"))?
                            .to_string(),
                    );
                }
            }
            "tare_w" => {
                if !v.is_null() {
                    patch.tare_w = Some(
                        v.as_f64()
                            .ok_or_else(|| format!("tare_w must be a number, got {v}"))?,
                    );
                }
            }
            "nominal_watts" => {
                if !v.is_null() {
                    patch.nominal_watts = Some(
                        v.as_f64()
                            .ok_or_else(|| format!("nominal_watts must be a number, got {v}"))?,
                    );
                }
            }
            "ups_enabled" => {
                if !v.is_null() {
                    patch.ups_enabled = Some(
                        v.as_bool()
                            .ok_or_else(|| format!("ups_enabled must be a boolean, got {v}"))?,
                    );
                }
            }
            "ups_provider" => {
                if !v.is_null() {
                    patch.ups_provider = Some(
                        v.as_str()
                            .ok_or_else(|| format!("ups_provider must be a string, got {v}"))?
                            .to_string(),
                    );
                }
            }
            "ups_target" => {
                if !v.is_null() {
                    patch.ups_target = Some(
                        v.as_str()
                            .ok_or_else(|| format!("ups_target must be a string, got {v}"))?
                            .to_string(),
                    );
                }
            }
            "clear_cost" => {
                if !v.is_null() {
                    patch.clear_cost = v
                        .as_bool()
                        .ok_or_else(|| format!("clear_cost must be a boolean, got {v}"))?;
                }
            }
            other => return Err(format!("unknown key '{other}' in energy patch")),
        }
    }
    Ok(patch)
}

pub fn validate_energy_patch(patch: &EnergyConfigPatch) -> Result<(), String> {
    if let Some(rate) = patch.cost_per_kwh {
        if !rate.is_finite() || !(0.0..=10.0).contains(&rate) {
            return Err("cost_per_kwh must be a finite number in 0.0..=10.0".to_string());
        }
    }
    if let Some(ref cur) = patch.currency {
        let trimmed = cur.trim();
        if trimmed.len() != 3 || !trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err("currency must be a 3-letter ASCII code (for example USD)".to_string());
        }
    }
    if let Some(tare) = patch.tare_w {
        if !tare.is_finite() || !(0.0..=5_000.0).contains(&tare) {
            return Err("tare_w must be a finite number in 0.0..=5000.0".to_string());
        }
    }
    if let Some(nom) = patch.nominal_watts {
        if !nom.is_finite() || !(1.0..=20_000.0).contains(&nom) {
            return Err("nominal_watts must be a finite number in 1.0..=20000.0".to_string());
        }
    }
    Ok(())
}

pub fn apply_patch_to_value(root: &mut Value, patch: &EnergyConfigPatch) -> Result<(), String> {
    validate_energy_patch(patch)?;
    if !root.is_object() {
        *root = json!({});
    }
    let root_obj = root.as_object_mut().ok_or("config root is not an object")?;
    let energy_val = root_obj
        .entry("energy".to_string())
        .or_insert_with(|| json!({}));
    if !energy_val.is_object() {
        *energy_val = json!({});
    }
    let energy = energy_val
        .as_object_mut()
        .ok_or("config.energy is not an object")?;

    if patch.clear_cost {
        energy.remove("cost_per_kwh");
    } else if let Some(rate) = patch.cost_per_kwh {
        energy.insert("cost_per_kwh".to_string(), json!(rate));
    }
    if let Some(ref cur) = patch.currency {
        energy.insert(
            "currency".to_string(),
            json!(cur.trim().to_ascii_uppercase()),
        );
    }
    if patch.tare_w.is_some()
        || patch.nominal_watts.is_some()
        || patch.ups_enabled.is_some()
        || patch.ups_provider.is_some()
        || patch.ups_target.is_some()
    {
        let ups_val = energy.entry("ups".to_string()).or_insert_with(|| json!({}));
        if !ups_val.is_object() {
            *ups_val = json!({});
        }
        let ups = ups_val
            .as_object_mut()
            .ok_or("config.energy.ups is not an object")?;
        if let Some(en) = patch.ups_enabled {
            ups.insert("enabled".to_string(), json!(en));
        }
        if let Some(tare) = patch.tare_w {
            ups.insert("tare_w".to_string(), json!(tare));
        }
        if let Some(nom) = patch.nominal_watts {
            ups.insert("nominal_watts".to_string(), json!(nom));
        }
        if let Some(ref prov) = patch.ups_provider {
            ups.insert("provider".to_string(), json!(prov.trim()));
        }
        if let Some(ref tgt) = patch.ups_target {
            ups.insert("target".to_string(), json!(tgt.trim()));
        }
    }
    Ok(())
}

pub fn apply_patch_to_config_path(
    config_path: &Path,
    patch: &EnergyConfigPatch,
) -> Result<super::EnergyConfig, String> {
    validate_energy_patch(patch)?;
    let mut root: Value = if config_path.exists() {
        let text = fs::read_to_string(config_path)
            .map_err(|e| format!("cannot read {}: {e}", config_path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("invalid JSON in {}: {e}", config_path.display()))?
    } else {
        json!({"schema_version": crate::schema::CONFIG_SCHEMA_VERSION})
    };
    apply_patch_to_value(&mut root, patch)?;
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create dir: {e}"))?;
    }
    let formatted =
        serde_json::to_string_pretty(&root).map_err(|e| format!("encode JSON: {e}"))? + "\n";
    kit::atomic_write(config_path, formatted.as_bytes(), None)?;
    Ok(load_config(Some(config_path)))
}

pub fn apply_patch_to_state(
    state_dir: &Path,
    patch: &EnergyConfigPatch,
) -> Result<super::EnergyConfig, String> {
    apply_patch_to_config_path(&state_dir.join("config.json"), patch)
}

/// `POST /admin/energy`: update end-user `cost_per_kwh`, `currency`, `tare_w`,
/// `nominal_watts`, or `ups_enabled` in `config.json` (admin-token protected).
pub async fn handle_update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if body.is_empty() {
        return GatewayError::invalid_request("empty request body").into_response();
    }
    if body.len() > MAX_ENERGY_BODY_BYTES {
        return GatewayError::invalid_request("request body exceeds 16 KiB limit").into_response();
    }
    let body_val: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) => v,
        Err(e) => {
            return GatewayError::invalid_request(format!("invalid JSON body: {e}")).into_response()
        }
    };
    let patch = match parse_energy_patch_value(&body_val) {
        Ok(p) => p,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    if let Err(e) = validate_energy_patch(&patch) {
        return GatewayError::invalid_request(e).into_response();
    }
    let cfg_path = gateway_config_path(&state);
    let updated =
        tokio::task::spawn_blocking(move || apply_patch_to_config_path(&cfg_path, &patch))
            .await
            .unwrap_or_else(|_| Err("energy config update panicked".to_string()));
    match updated {
        Ok(cfg) => json_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "config": super::report::config_summary_json(&cfg),
            }),
        ),
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}

pub fn cmd_energy_set(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty()
        || argv
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE_SET}");
        return 0;
    }
    let mut patch = EnergyConfigPatch::default();
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let parse_f64 = |argv: &[String], i: &mut usize, inline: Option<&str>, flag: &str| {
            take_opt_val(argv, i, inline, flag).and_then(|s| {
                s.parse::<f64>()
                    .map_err(|_| format!("{flag} expects a number, got '{s}'"))
            })
        };
        match k {
            "--cost-per-kwh" => match parse_f64(argv, &mut i, inline, k) {
                Ok(v) => patch.cost_per_kwh = Some(v),
                Err(e) => {
                    eprintln!("locaility energy set: {e}");
                    return 2;
                }
            },
            "--clear-cost" => patch.clear_cost = true,
            "--currency" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => patch.currency = Some(v),
                Err(e) => {
                    eprintln!("locaility energy set: {e}");
                    return 2;
                }
            },
            "--tare-w" => match parse_f64(argv, &mut i, inline, k) {
                Ok(v) => patch.tare_w = Some(v),
                Err(e) => {
                    eprintln!("locaility energy set: {e}");
                    return 2;
                }
            },
            "--nominal-watts" => match parse_f64(argv, &mut i, inline, k) {
                Ok(v) => patch.nominal_watts = Some(v),
                Err(e) => {
                    eprintln!("locaility energy set: {e}");
                    return 2;
                }
            },
            "--ups-enabled" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" => patch.ups_enabled = Some(true),
                    "false" | "0" | "no" | "off" => patch.ups_enabled = Some(false),
                    _ => {
                        eprintln!("locaility energy set: --ups-enabled expects true or false");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility energy set: {e}");
                    return 2;
                }
            },
            "--json" => json_out = true,
            other => {
                eprintln!("locaility energy set: unknown option '{other}'\n{USAGE_SET}");
                return 2;
            }
        }
        i += 1;
    }

    match apply_patch_to_state(state_dir, &patch) {
        Ok(cfg) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "config": super::report::config_summary_json(&cfg),
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!(
                    "Updated energy settings: cost_per_kwh={:?} {}, tare_w={:?} W, nominal_watts={:?} W, ups.enabled={}",
                    cfg.cost_per_kwh, cfg.currency, cfg.ups.tare_w, cfg.ups.nominal_watts, cfg.ups.enabled
                );
            }
            0
        }
        Err(e) => {
            eprintln!("locaility energy set: {e}");
            2
        }
    }
}
