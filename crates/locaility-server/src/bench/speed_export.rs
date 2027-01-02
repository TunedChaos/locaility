// crates/locaility-server/src/bench/speed_export.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility bench speed show` and scrubbed `export` (issue #85).
//!
//! Uses pure `std` scanners (no new regex dependency) mirroring every rule in
//! `scripts/scrub-check.sh`, plus the local hostname and optional
//! `scripts/scrub-extra.txt`. Export fails closed if any rule still matches.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::bench::speed::{render_json, render_table};
use crate::bench::speed_store::{latest_by_model, open as open_speed_store, SpeedBenchRow};
#[cfg(test)]
pub use locaility_core::scrub::find_scrub_violations;
pub use locaility_core::scrub::{
    load_extra_patterns, local_hostname, sanitize_string, verify_scrubbed,
};

const CSV_COLUMNS: [&str; 17] = [
    "measured_at",
    "mode",
    "model",
    "hf_repo",
    "quant",
    "file_bytes",
    "arch",
    "active_params_b",
    "ctx",
    "backend",
    "device",
    "backend_build",
    "profile",
    "pp_tok_s",
    "tg_tok_s",
    "tg_stddev",
    "ttft_ms",
];

/// Entry point for `locaility bench speed show [MODEL...] [--json]`.
pub fn cmd_show(argv: &[String], state_dir: &Path) -> i32 {
    let mut models = Vec::new();
    let mut as_json = false;
    for arg in argv {
        match arg.as_str() {
            "-h" | "--help" | "help" => {
                println!("usage: locaility bench speed show [MODEL...] [--json]");
                return 0;
            }
            "--json" => as_json = true,
            other if other.starts_with('-') => {
                eprintln!("locaility bench speed show: unknown option '{other}'");
                return 2;
            }
            other => models.push(other.to_string()),
        }
    }
    let filter = (!models.is_empty()).then_some(models.as_slice());
    let rows = match load_rows(state_dir, filter) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility bench speed show: {e}");
            return 1;
        }
    };
    if as_json {
        println!("{}", render_json(&rows, &[]));
    } else {
        print!("{}", render_table(&rows, &[]));
    }
    0
}

/// Entry point for `locaility bench speed export --out PATH [--format json|csv] [MODEL...]`.
pub fn cmd_export(argv: &[String], state_dir: &Path) -> i32 {
    let mut models = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut format = "json".to_string();
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let next_val = |idx: &mut usize, inline: Option<&str>, flag: &str| -> Result<String, i32> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *idx += 1;
            argv.get(*idx).cloned().ok_or_else(|| {
                eprintln!("locaility bench speed export: {flag} needs a value");
                2
            })
        };
        match k {
            "-h" | "--help" | "help" => {
                println!(
                    "usage: locaility bench speed export --out PATH [--format json|csv] [MODEL...]"
                );
                return 0;
            }
            "--out" => match next_val(&mut i, inline, k) {
                Ok(v) if !v.trim().is_empty() => out = Some(PathBuf::from(v)),
                Ok(_) => {
                    eprintln!("locaility bench speed export: --out needs a non-empty path");
                    return 2;
                }
                Err(code) => return code,
            },
            "--format" => match next_val(&mut i, inline, k) {
                Ok(v) => format = v,
                Err(code) => return code,
            },
            other if other.starts_with('-') => {
                eprintln!("locaility bench speed export: unknown option '{other}'");
                return 2;
            }
            _ => models.push(argv[i].clone()),
        }
        i += 1;
    }
    let Some(out_path) = out else {
        eprintln!("locaility bench speed export: --out PATH is required");
        return 2;
    };
    if format != "json" && format != "csv" {
        eprintln!("locaility bench speed export: --format must be json or csv");
        return 2;
    }
    let filter = (!models.is_empty()).then_some(models.as_slice());
    let rows = match load_rows(state_dir, filter) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility bench speed export: {e}");
            return 1;
        }
    };
    let hostname = local_hostname();
    let extra = load_extra_patterns();
    let text = match export_rows_to_string(&rows, &format, hostname.as_deref(), &extra) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("locaility bench speed export: {e}");
            return 1;
        }
    };
    if let Err(e) = fs::write(&out_path, text) {
        eprintln!(
            "locaility bench speed export: cannot write {}: {e}",
            out_path.display()
        );
        return 1;
    }
    eprintln!(
        "locaility bench speed export: wrote {} row(s) to {}",
        rows.len(),
        out_path.display()
    );
    0
}

fn load_rows(state_dir: &Path, models: Option<&[String]>) -> Result<Vec<SpeedBenchRow>, String> {
    if !state_dir.join("locaility.db").is_file() {
        return Ok(Vec::new());
    }
    let conn = open_speed_store(state_dir)?;
    latest_by_model(&conn, models)
}

/// Sanitize rows, render JSON or CSV, and fail closed if any scrub rule matches.
pub fn export_rows_to_string(
    rows: &[SpeedBenchRow],
    format: &str,
    hostname: Option<&str>,
    extra: &[String],
) -> Result<String, String> {
    if format != "json" && format != "csv" {
        return Err(format!("unknown export format '{format}'"));
    }
    let cleaned: Vec<Value> = rows
        .iter()
        .map(|r| sanitize_value(&r.to_json(), hostname, extra))
        .collect();
    let text = if format == "json" {
        serde_json::to_string_pretty(&json!({
            "schema": 1,
            "results": cleaned,
            "skipped": [],
        }))
        .map(|s| format!("{s}\n"))
        .map_err(|e| e.to_string())?
    } else {
        render_csv(&cleaned)
    };
    if let Err(violations) = verify_scrubbed(&text, hostname, extra) {
        return Err(format!(
            "refusing export; scrub rules still matched: {}",
            violations.join(", ")
        ));
    }
    Ok(text)
}

fn render_csv(rows: &[Value]) -> String {
    let mut out = String::new();
    out.push_str(&CSV_COLUMNS.join(","));
    out.push('\n');
    for row in rows {
        let cells: Vec<String> = CSV_COLUMNS
            .iter()
            .map(|col| {
                let raw = match row.get(*col) {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                };
                csv_escape(&raw)
            })
            .collect();
        out.push_str(&cells.join(","));
        out.push('\n');
    }
    out
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Recursively sanitize a JSON value, omitting `raw_flags` to avoid leaking paths.
pub fn sanitize_value(value: &Value, hostname: Option<&str>, extra: &[String]) -> Value {
    match value {
        Value::String(s) => Value::String(sanitize_string(s, hostname, extra)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| sanitize_value(v, hostname, extra))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if k == "raw_flags" {
                    continue;
                }
                let sk = sanitize_string(k, hostname, extra);
                let mut sv = sanitize_value(v, hostname, extra);
                if sk == "energy" {
                    if let Some(emap) = sv.as_object_mut() {
                        let ref_wh = emap
                            .get("active_wall_wh")
                            .and_then(Value::as_f64)
                            .or_else(|| emap.get("wall_wh").and_then(Value::as_f64));
                        if let Some(wh) = ref_wh.filter(|w| w.is_finite() && *w >= 0.0) {
                            let rate = crate::bench::energy_window::DEFAULT_BENCH_COST_PER_KWH;
                            let norm_cost =
                                ((wh / 1000.0) * rate * 1_000_000.0).round() / 1_000_000.0;
                            emap.insert("cost_per_kwh".to_string(), json!(rate));
                            emap.insert(
                                "cost_per_kwh_source".to_string(),
                                json!("default_reference_usd"),
                            );
                            emap.insert("electricity_cost_usd".to_string(), json!(norm_cost));
                        } else {
                            emap.remove("cost_per_kwh");
                            emap.remove("cost_per_kwh_source");
                            emap.remove("electricity_cost_usd");
                        }
                    }
                }
                out.insert(sk, sv);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(model: &str, mode: &str, details: Value) -> SpeedBenchRow {
        SpeedBenchRow {
            id: None,
            measured_at: "2026-12-26T08:00:00Z".to_string(),
            mode: mode.to_string(),
            model: model.to_string(),
            hf_repo: Some("org/model".to_string()),
            quant: Some("IQ4_XS".to_string()),
            file_bytes: Some(1024),
            arch: Some("moe".to_string()),
            active_params_b: None,
            ctx: Some(131072),
            backend: Some("Vulkan".to_string()),
            device: Some("Vulkan0".to_string()),
            backend_build: Some("13146".to_string()),
            profile: Some("llamacpp-single".to_string()),
            gpu_class: Some("RDNA3".to_string()),
            gpu_memory_gib: Some(24.0),
            pp_tok_s: Some(2899.1),
            tg_tok_s: Some(128.7),
            tg_stddev: Some(0.19),
            ttft_ms: Some(12.5),
            repeats: 5,
            details,
        }
    }

    #[test]
    fn scrub_detects_and_redacts_all_planted_patterns() {
        let home_a = format!("/{}/alice/models/q.gguf", "home");
        let home_b = format!("/{}/Bob/models/q.gguf", "Users");
        let ip_1 = format!("{}.{}.{}.{}", 192, 168, 1, 42);
        let ip_2 = format!("{}.{}.{}.{}", 10, 0, 0, 5);
        let ip_3 = format!("{}.{}.{}.{}", 172, 16, 2, 3);
        let tok_sk = format!("sk-{}", "1".repeat(24));
        let tok_hf = format!("hf_{}", "2".repeat(24));
        let tok_ghp = format!("ghp_{}", "3".repeat(24));
        let tok_aws = format!("AKIA{}", "A".repeat(16));
        let em = "a\u{2014}b".to_string();
        let en = "c\u{2013}d".to_string();
        let planted = [
            home_a.as_str(),
            home_b.as_str(),
            ip_1.as_str(),
            ip_2.as_str(),
            ip_3.as_str(),
            tok_sk.as_str(),
            tok_hf.as_str(),
            tok_ghp.as_str(),
            tok_aws.as_str(),
            em.as_str(),
            en.as_str(),
            "my-workstation",
            "SECRET_EXTRA_WORD",
        ];
        let extra = vec!["SECRET_EXTRA_WORD".to_string()];
        for item in planted {
            let hits = find_scrub_violations(item, Some("my-workstation"), &extra);
            assert!(!hits.is_empty(), "expected violation for {item}");
            let clean = sanitize_string(item, Some("my-workstation"), &extra);
            assert!(
                find_scrub_violations(&clean, Some("my-workstation"), &extra).is_empty(),
                "dirty after scrub: {clean}"
            );
        }
        assert!(find_scrub_violations("203.0.113.10", Some("my-workstation"), &extra).is_empty());
    }

    #[test]
    fn export_json_and_csv_scrub_and_drop_raw_flags() {
        let home_path = format!("/{}/alice/m.gguf", "home");
        let priv_ip = format!("{}.{}.{}.{}", 192, 168, 1, 10);
        let tok_hf = format!("hf_{}", "9".repeat(24));
        let dirty = json!({
            "note": format!("ran on my-workstation at {priv_ip} from {home_path}"),
            "raw_flags": ["-m", home_path],
            "settings": {"key": tok_hf}
        });
        let rows = vec![sample_row("qwen4", "raw", dirty)];
        let json_out = export_rows_to_string(&rows, "json", Some("my-workstation"), &[]).unwrap();
        assert!(!json_out.contains("raw_flags"));
        assert!(!json_out.contains(&home_path));
        assert!(!json_out.contains(&priv_ip));
        assert!(!json_out.contains("my-workstation"));
        assert!(!json_out.contains(&tok_hf));
        let parsed: Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed["schema"], 1);
        assert_eq!(parsed["results"][0]["model"], "qwen4");

        let csv_out = export_rows_to_string(&rows, "csv", Some("my-workstation"), &[]).unwrap();
        assert!(csv_out.starts_with("measured_at,mode,model,"));
        assert!(csv_out.contains(",raw,qwen4,"));
        assert_eq!(csv_escape("a,b\"c"), "\"a,b\"\"c\"");
    }

    #[test]
    fn show_handles_empty_and_populated_store() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-show");
        assert_eq!(cmd_show(&["--json".to_string()], &dir), 0);
        let conn = open_speed_store(&dir).unwrap();
        let r = sample_row("qwen4", "served", json!({"settings": {}}));
        crate::bench::speed_store::insert_speed_run(&conn, &r).unwrap();
        drop(conn);
        assert_eq!(cmd_show(&["qwen4".to_string()], &dir), 0);
        let out_file = dir.join("export.json");
        assert_eq!(
            cmd_export(
                &["--out".to_string(), out_file.to_string_lossy().into_owned()],
                &dir
            ),
            0
        );
        assert!(out_file.is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
