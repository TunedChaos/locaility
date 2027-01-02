// crates/locaility-domain/src/finder/actions_register.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! GGUF config registration, gateway/harness reload notifications, download
//! JSONL audit logging, and SQLite pending-download queue helpers.

use std::fs::{self, OpenOptions};
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};

use super::save_config_with_backup;
use crate::cli_kit::load_config_json;
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::clock;
use crate::config::{Config, ModelSpec};
use crate::finder::estimate::MemEstimate;
use crate::finder::{FindError, GIB};
use crate::http_client;
use crate::selector;

pub struct RegisterGgufArgs<'a> {
    pub state_dir: &'a Path,
    pub name: &'a str,
    pub repo: &'a str,
    pub quant: &'a str,
    pub size_bytes: u64,
    pub cap: &'a str,
    pub date: &'a str,
    pub ctx: usize,
    pub est: Option<&'a MemEstimate>,
    pub slot: Option<&'a str>,
    pub params_b: Option<f64>,
    pub pinned_revision: Option<&'a str>,
    pub sha256_digests: &'a std::collections::BTreeMap<String, String>,
    pub hf_detail: Option<&'a Value>,
    pub license_id: Option<&'a str>,
    pub runtime: Option<&'a str>,
    pub adapter_of: Option<&'a str>,
    pub lora_scale: Option<f64>,
}

pub fn register_gguf(cfg: &mut Value, args: &RegisterGgufArgs<'_>) -> Result<(), FindError> {
    let obj = cfg.as_object_mut().unwrap();
    let models = obj
        .entry("models")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    let size_gib = ((args.size_bytes as f64 / GIB) * 100.0).round() / 100.0;
    let mem_gib = args
        .est
        .map(|e| (e.total_gib * 100.0).round() / 100.0)
        .unwrap_or_else(|| ((size_gib * 1.25).max(0.25) * 100.0).round() / 100.0);
    let mut entry = json!({
        "source": format!("{}:{}", args.repo, args.quant),
        "memory_gib": mem_gib,
        "size_gib": size_gib,
        "context": args.ctx,
        "roles": [args.cap],
        "capabilities": [args.cap],
        "pick": format!("added for {} on {}; not benchmarked", args.cap, args.date),
        "added_by": "llm-find",
        "added": args.date,
    });
    let mut facets: Vec<String> = Vec::new();
    let mut modalities: Vec<String> = Vec::new();
    if let Some((fp, seed)) = crate::facets::resolve_freeform_facet(args.cap) {
        if fp.as_str() != "general" {
            facets.push(fp.as_str().to_string());
        }
        if let Some(s) = seed {
            for m in s.required_modalities {
                let ms = m.as_str().to_string();
                if !modalities.contains(&ms) {
                    modalities.push(ms);
                }
            }
        }
    }
    if let Some(det) = args.hf_detail {
        let h = crate::facets::harvest_from_hf_detail(det);
        for f in h.facets {
            if !facets.contains(&f) {
                facets.push(f);
            }
        }
        for m in h.modalities {
            if !modalities.contains(&m) {
                modalities.push(m);
            }
        }
        if let Some(bm) = h.base_model {
            entry["base_model"] = json!(bm);
        }
    }
    if let Some(first_rel) = args.sha256_digests.keys().next() {
        crate::finder::media_lora::harvest_cached_gguf_facets(
            args.repo,
            first_rel,
            &mut facets,
            &mut modalities,
        );
    }
    if !facets.is_empty() {
        entry["facets"] = json!(facets);
    }
    if !modalities.is_empty() {
        entry["modalities"] = json!(modalities);
    }
    crate::finder::media_lora::apply_media_lora_registration_fields(
        &mut entry,
        args.runtime,
        args.adapter_of,
        args.lora_scale,
    );
    if let Some(pb) = args.params_b.filter(|&v| v > 0.0) {
        entry["params_b"] = json!((pb * 100.0).round() / 100.0);
    }
    if let Some(rev) = args.pinned_revision.filter(|s| !s.is_empty()) {
        entry["pinned_revision"] = json!(rev);
    }
    if !args.sha256_digests.is_empty() {
        entry["sha256_digests"] = json!(args.sha256_digests);
    }
    if let Some(lid) = args.license_id.filter(|s| !s.is_empty()) {
        entry["license_id"] = json!(lid);
    }
    let spec: ModelSpec = serde_json::from_value(entry.clone()).unwrap_or_default();
    entry["tier"] = json!(selector::infer_tier(args.name, &spec).as_str());
    if let Some(s) = args.slot {
        entry["pin"] = json!(s);
    }
    models.insert(args.name.to_string(), entry);
    save_config_with_backup(args.state_dir, cfg)
}

/// Ask a running gateway to reload its config. Returns the status line to print, or None
/// when there is nothing to say (no config). Never fails the caller.
pub async fn notify_gateway_msg(state_dir: &Path) -> Option<String> {
    let Ok(cfg) = Config::load(&state_dir.join("config.json")) else {
        return None;
    };
    if gateway_is_up(&cfg).await {
        let url = format!("{}/admin/reload", gateway_url(&cfg));
        Some(
            match http_client::post_json(&url, &admin_headers(&cfg), &json!({}), 5.0).await {
                Ok((_, res)) => format!("gateway:     reloaded ({res})"),
                Err(e) => {
                    format!("gateway:     reload failed ({e}); restart it to apply the change")
                }
            },
        )
    } else {
        Some(
            "note:        the gateway is not running; the next \"llm-use up\" picks this up".into(),
        )
    }
}

pub async fn notify_gateway(state_dir: &Path) {
    if let Some(line) = notify_gateway_msg(state_dir).await {
        println!("{line}");
    }
}

/// Best-effort: refresh the saved harness config after the model or tool list changed.
/// Returns the line to print, or None when there is nothing to say. Never fails.
pub fn sync_harness_msg(state_dir: &Path) -> Option<String> {
    let cfg = load_state_config(state_dir);
    match crate::harness::wire::sync_saved_harness(state_dir, &cfg, false) {
        Ok(Some(id)) => Some(format!("harness:     synced {id}")),
        Ok(None) => None,
        Err(e) => Some(format!("harness:     sync failed: {e}")),
    }
}

pub struct LogDownloadArgs<'a> {
    pub state_dir: &'a Path,
    pub name: &'a str,
    pub repo: &'a str,
    pub cap: &'a str,
    pub kind: &'a str,
    pub size_bytes: u64,
    pub quant: Option<&'a str>,
    pub agent: Option<&'a str>,
}

pub fn log_download(args: &LogDownloadArgs<'_>) {
    let rec = json!({
        "ts": clock::utc_now_iso(),
        "agent": args.agent.unwrap_or("unknown"),
        "name": args.name,
        "repo": args.repo,
        "capability": args.cap,
        "kind": args.kind,
        "size_gib": ((args.size_bytes as f64 / GIB) * 1000.0).round() / 1000.0,
        "quant": args.quant,
    });
    let _ = fs::create_dir_all(args.state_dir);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(args.state_dir.join("downloads.jsonl"))
    {
        use std::io::Write;
        let _ = writeln!(f, "{rec}");
    }
}

pub const DOWNLOADS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY,
    model TEXT NOT NULL,
    source TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'cancelled')),
    bytes_total INTEGER,
    bytes_done INTEGER,
    started_at TEXT,
    finished_at TEXT,
    error TEXT
);";

pub fn open_downloads_db(state_dir: &Path) -> Result<Connection, FindError> {
    let _ = fs::create_dir_all(state_dir);
    let conn = Connection::open(state_dir.join("locaility.db"))
        .map_err(|e| FindError::new(format!("cannot open locaility.db: {e}"), 2))?;
    conn.execute_batch(DOWNLOADS_SCHEMA)
        .map_err(|e| FindError::new(format!("downloads schema error: {e}"), 2))?;
    Ok(conn)
}

pub fn queue_pending(
    state_dir: &Path,
    model: &str,
    plan: &Value,
    bytes_total: u64,
) -> Result<(), FindError> {
    let conn = open_downloads_db(state_dir)?;
    conn.execute(
        "INSERT INTO downloads (model, source, state, bytes_total) VALUES (?1, ?2, 'pending', ?3)",
        rusqlite::params![
            model,
            serde_json::to_string(plan).unwrap_or_default(),
            bytes_total as i64
        ],
    )
    .map_err(|e| FindError::new(format!("cannot queue pending download: {e}"), 2))?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct PendingRow {
    pub id: i64,
    pub model: String,
    pub source: String,
    pub state: String,
    pub bytes_total: i64,
}

pub fn pending_rows(state_dir: &Path) -> Result<Vec<PendingRow>, FindError> {
    let conn = open_downloads_db(state_dir)?;
    let mut stmt = conn
        .prepare("SELECT id, model, source, state, COALESCE(bytes_total, 0) FROM downloads WHERE state IN ('pending', 'running') ORDER BY id")
        .map_err(|e| FindError::new(e.to_string(), 2))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(PendingRow {
                id: r.get(0)?,
                model: r.get(1)?,
                source: r.get(2)?,
                state: r.get(3)?,
                bytes_total: r.get(4)?,
            })
        })
        .map_err(|e| FindError::new(e.to_string(), 2))?;
    Ok(rows.filter_map(Result::ok).collect())
}

pub fn normalized_models_map(cfg: &Value) -> Vec<(String, Value)> {
    match cfg.get("models") {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|m| Some((m.get("name")?.as_str()?.to_string(), m.clone())))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn load_state_config(state_dir: &Path) -> Value {
    load_config_json(state_dir)
}
