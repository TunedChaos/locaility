// gateway/src/finder/remote.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator client helpers for inspecting remote worker model capacity and
//! running dry-run / explicitly confirmed remote downloads (issue #59).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_use::{admin_headers, gateway_url};
use crate::config::Config;
use crate::finder::commands::{NeedOpts, NeedReport};
use crate::finder::estimate::SlotBudget;
use crate::finder::get::GetRequest;
use crate::finder::hf::{load_catalog, resolve};
use crate::finder::hf_rank::{find_candidates, CandidateQuery};
use crate::finder::{fmt_gib, FindError, DEFAULT_DISK_MARGIN_GIB, DEFAULT_QUIET_HOURS, GIB};
use crate::http_client;

fn validate_node_name(node: &str) -> Result<&str, FindError> {
    let trimmed = node.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return Err(FindError::new(format!("invalid node name '{node}'"), 2));
    }
    Ok(trimmed)
}

fn gateway_client(state_dir: &Path) -> (String, Vec<(&'static str, String)>) {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    (gateway_url(&cfg), admin_headers(&cfg))
}

fn extract_error_msg(body: &Value, status: u16) -> String {
    body.get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("gateway returned HTTP {status}"))
}

fn remote_providers(cap: &str, inventory: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for section in ["models", "tools"] {
        let Some(items) = inventory.get(section).and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            if item.get("installed").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let caps: BTreeSet<&str> = item
                .get("capabilities")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if caps.contains(cap) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// Fetch remote worker capacity and models from the coordinator admin API, then
/// rank Hugging Face candidates against that worker's slots and free disk space.
pub async fn remote_need_report(
    node: &str,
    words: &[String],
    opts: &NeedOpts,
    state_dir: &Path,
) -> Result<NeedReport, FindError> {
    let node = validate_node_name(node)?.to_string();
    let (base, hdrs) = gateway_client(state_dir);
    let url = format!("{base}/admin/nodes/{node}/models");
    let (status, inv) = http_client::get_json(&url, &hdrs, 20.0)
        .await
        .map_err(|e| FindError::new(format!("cannot reach coordinator at {base}: {e}"), 1))?;
    if !(200..300).contains(&status) {
        return Err(FindError::new(extract_error_msg(&inv, status), 1));
    }

    let disk_free_gib = inv
        .get("disk_free_gib")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let disk_margin_gib = inv
        .get("disk_margin_gib")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_DISK_MARGIN_GIB);
    let ram_free_gib = inv
        .get("ram_free_gib")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let kv_factor = inv.get("kv_factor").and_then(Value::as_f64).unwrap_or(0.5);
    let quiet_hours = inv
        .get("quiet_hours")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_QUIET_HOURS)
        .to_string();
    let inside_quiet = inv
        .get("inside_quiet")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_downloads = inv
        .get("allow_downloads")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let download_running = inv
        .get("download_running")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut slots: Vec<SlotBudget> = inv
        .get("slots")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| SlotBudget {
                    name: s
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("slot")
                        .to_string(),
                    role: s
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("general")
                        .to_string(),
                    memory_gib: opts
                        .max_gb
                        .or_else(|| s.get("memory_gib").and_then(Value::as_f64)),
                })
                .collect()
        })
        .unwrap_or_default();
    let memory_budget_gib = opts
        .max_gb
        .or_else(|| inv.get("memory_budget_gib").and_then(Value::as_f64))
        .or_else(|| slots.iter().filter_map(|s| s.memory_gib).reduce(f64::max))
        .unwrap_or(0.0);
    if slots.is_empty() && memory_budget_gib > 0.0 {
        slots.push(SlotBudget {
            name: "slot1".to_string(),
            role: "general".to_string(),
            memory_gib: Some(memory_budget_gib),
        });
    }

    let words_owned = words.to_vec();
    let opts_owned = opts.clone();
    let state_dir_owned = state_dir.to_path_buf();
    let inv_clone = inv.clone();

    tokio::task::spawn_blocking(move || {
        let (caps, _) = load_catalog(&state_dir_owned)?;
        let resolved = resolve(&words_owned, &caps)?;
        let mut covered = BTreeMap::new();
        let mut candidates = BTreeMap::new();
        for cap in &resolved {
            let who = remote_providers(cap, &inv_clone);
            let skip = !who.is_empty() && !opts_owned.all;
            covered.insert(cap.clone(), who);
            if skip {
                continue;
            }
            let spec = caps
                .iter()
                .find(|(k, _)| k == cap)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| json!({}));
            let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("gguf");
            let rows = find_candidates(&CandidateQuery {
                cap_name: cap,
                spec: &spec,
                kind,
                budget_bytes: (memory_budget_gib * GIB) as u64,
                gated: opts_owned.gated,
                slots: &slots,
                kv_factor,
                ram_free_gib,
                disk_free_gib,
                disk_margin_gib,
            })?;
            candidates.insert(cap.clone(), rows);
        }

        Ok(NeedReport {
            query: words_owned.join(" "),
            resolved,
            covered,
            candidates,
            budget: json!({
                "node": node,
                "memory_budget_gib": memory_budget_gib,
                "free_disk_gib": disk_free_gib,
                "disk_margin_gib": disk_margin_gib,
                "quiet_hours": quiet_hours,
                "inside_quiet": inside_quiet,
                "allow_downloads": allow_downloads,
                "download_running": download_running,
            }),
        })
    })
    .await
    .map_err(|e| FindError::new(format!("remote need task failed: {e}"), 1))?
}

/// Call the coordinator admin API to plan (dry-run) or execute an explicitly
/// approved download on a remote worker node.
pub async fn remote_get_json(
    node: &str,
    req: &GetRequest,
    state_dir: &Path,
) -> Result<(u16, Value), FindError> {
    let node = validate_node_name(node)?;
    let (base, hdrs) = gateway_client(state_dir);
    let mut payload = json!({
        "repo": req.repo,
        "capability": req.capability,
        "quant": req.quant,
        "name": req.name,
        "ctx": req.ctx,
        "slot": req.slot,
        "agent": req.agent,
        "now": req.now,
        "schedule": req.schedule,
        "max_gb": req.max_gb,
        "include": req.includes,
        "pip": req.pip,
        "python": req.python,
        "run": req.run,
        "revision": req.revision,
        "allow_unverified_org": req.allow_unverified_org,
        "accept_license": req.accept_license,
        "runtime": req.runtime,
        "adapter_of": req.adapter_of,
        "lora_scale": req.lora_scale,
    });
    let (path, timeout) = if req.download || req.schedule {
        payload["confirmed"] = json!(true);
        (
            format!("/admin/nodes/{node}/download"),
            if req.schedule { 60.0 } else { 1800.0 },
        )
    } else {
        (format!("/admin/nodes/{node}/download/plan"), 60.0)
    };
    let url = format!("{base}{path}");
    http_client::post_json(&url, &hdrs, &payload, timeout)
        .await
        .map_err(|e| FindError::new(format!("cannot reach coordinator at {base}: {e}"), 1))
}

/// Print the human-readable output for a remote `llm-find get --node <name>` response.
pub fn render_remote_get(node: &str, status: u16, body: &Value) -> Result<i32, FindError> {
    if status >= 400 && body.get("error").is_some() {
        let code = body
            .get("error")
            .and_then(|e| e.get("exit_code"))
            .and_then(Value::as_i64)
            .map(|c| c as i32)
            .unwrap_or(1);
        return Err(FindError::new(extract_error_msg(body, status), code));
    }
    println!("node:        {node}");
    println!("repo:        {}", body["repo"].as_str().unwrap_or(""));
    println!("capability:  {}", body["capability"].as_str().unwrap_or(""));
    println!("kind:        {}", body["kind"].as_str().unwrap_or(""));
    println!("name:        {}", body["name"].as_str().unwrap_or(""));
    if let Some(q) = body.get("quant").and_then(Value::as_str) {
        println!("quant:       {q}");
    }
    if let Some(sz) = body
        .get("download_size_gib")
        .or_else(|| body.get("size_gib"))
        .and_then(Value::as_f64)
    {
        println!("download:    {} GiB", fmt_gib(sz));
    }
    if let (Some(est), Some(bud)) = (
        body.get("memory_estimate_gib").and_then(Value::as_f64),
        body.get("slot_budget_gib").and_then(Value::as_f64),
    ) {
        println!(
            "memory est:  {} GiB (slot budget {} GiB)",
            fmt_gib(est),
            fmt_gib(bud)
        );
    }
    if let (Some(before), Some(after)) = (
        body.get("disk_free_before_gib").and_then(Value::as_f64),
        body.get("disk_free_after_gib").and_then(Value::as_f64),
    ) {
        let margin = body
            .get("disk_margin_gib")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        println!(
            "free disk:   {} GiB -> {} GiB after (margin {} GiB)",
            fmt_gib(before),
            fmt_gib(after),
            fmt_gib(margin)
        );
    }
    if let Some(qh) = body.get("quiet_hours").and_then(Value::as_str) {
        let inside = body
            .get("inside_quiet")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        println!(
            "quiet hours: {qh} ({})",
            if inside { "inside" } else { "outside" }
        );
    }
    if body.get("allow_downloads").and_then(Value::as_bool) == Some(false) {
        println!(
            "worker opt-in: DISABLED (start worker with --allow-downloads or allow_downloads: true to allow downloads)"
        );
    }
    if let Some(arr) = body.get("blocked").and_then(Value::as_array) {
        for b in arr {
            let code = b.get("code").and_then(Value::as_i64).unwrap_or(1);
            let msg = b.get("message").and_then(Value::as_str).unwrap_or("");
            println!("BLOCKED ({code}): {msg}");
        }
    }
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(0) as i32;
    if body.get("scheduled").and_then(Value::as_bool) == Some(true) {
        let name = body["name"].as_str().unwrap_or("");
        let qh = body["quiet_hours"].as_str().unwrap_or(DEFAULT_QUIET_HOURS);
        println!("scheduled on node '{node}': {name} for quiet hours {qh}");
        return Ok(0);
    }
    if code != 0 {
        return Ok(code);
    }
    if body.get("downloaded").and_then(Value::as_bool) != Some(true) {
        println!(
            "\ndry run on node '{node}': nothing downloaded. Present the node name, size, memory estimate, and free disk space for explicit user approval, then re-run with --node {node} --download."
        );
        if let Some(cmds) = body.get("commands").and_then(Value::as_array) {
            for c in cmds.iter().filter_map(Value::as_str) {
                println!("command:     {c}");
            }
        }
        return Ok(0);
    }
    println!(
        "downloaded and registered on node '{node}': {}",
        body["name"].as_str().unwrap_or("")
    );
    Ok(0)
}
