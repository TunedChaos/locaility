// crates/locaility-domain/src/finder/harvest_cmd.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local GGUF header + optional allowlisted registry (`--remote`) facet backfill
//! harvester (`llm-find harvest [MODEL] [--apply] [--remote] [--json]`).
//!
//! Scans cached `.gguf` headers in O(1) streaming memory without re-downloading
//! weights, combines configured `ModelSpec` metadata and optional Hugging Face
//! model-card metadata, previews per-model `facets`/`modalities`/`base_model`
//! diffs (dry-run by default), and atomically updates `config.json` on `--apply`.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{Config, ModelSpec};
use crate::facets::harvest::harvest_from_model_spec;
use crate::facets::{harvest_from_gguf_meta, harvest_from_hf_detail};
use crate::finder::actions::{
    load_state_config, normalized_models_map, notify_gateway, save_config_with_backup,
};
use crate::finder::gguf_header::extract_gguf_model_meta;
use crate::finder::hf::fetch_details;
use crate::finder::trust::check_hf_repo_provenance;
use crate::finder::FindError;
use crate::runtime::probe_cached_gguf_path;

const HARVEST_USAGE: &str =
    "llm-find harvest: scan cached GGUF headers and backfill specialty facets/modalities.

  llm-find harvest [MODEL] [--apply] [--remote] [--json]

Dry-run by default. Inspects configured models and local cached `.gguf` headers
in O(1) memory (plus allowlisted Hugging Face model cards when --remote is set)
and computes additive `facets`, `modalities`, `base_model`, and `adapter_of`
metadata without re-downloading model weights. Pass --apply to atomically back up
and update config.json.";

#[derive(Debug, Clone, Default)]
pub struct HarvestOpts {
    pub target_model: Option<String>,
    pub apply: bool,
    pub remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelHarvestDiff {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub gguf_inspected: bool,
    pub has_mmproj_on_disk: bool,
    pub sources_used: Vec<String>,
    pub facets: Vec<String>,
    pub added_facets: Vec<String>,
    pub modalities: Vec<String>,
    pub added_modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant_quality: Option<String>,
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarvestReport {
    pub dry_run: bool,
    pub remote_queried: bool,
    pub total_models: usize,
    pub changed_models: usize,
    pub gguf_headers_scanned: usize,
    pub models: Vec<ModelHarvestDiff>,
}

fn push_unique_str(out: &mut Vec<String>, val: String) {
    if !val.is_empty() && !out.contains(&val) {
        out.push(val);
    }
}

fn extract_hf_repo_slug(source: Option<&str>) -> Option<&str> {
    let raw = source?.trim();
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.starts_with('~')
        || raw.starts_with('.')
        || raw.contains('\\')
        || raw.as_bytes().get(1) == Some(&b':')
        || raw.to_ascii_lowercase().ends_with(".gguf")
    {
        return None;
    }
    let repo = raw.split(':').next()?.trim();
    let mut parts = repo.split('/');
    let (Some(org), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    (!org.is_empty() && !name.is_empty()).then_some(repo)
}

/// Compute harvest diffs against `cfg` and (when `opts.apply` is true) mutate `cfg`
/// in memory with additive `facets`, `modalities`, `base_model`, and `adapter_of`.
pub fn harvest_into_config_value(
    cfg: &mut Value,
    opts: &HarvestOpts,
) -> Result<HarvestReport, FindError> {
    let typed_cfg = Config::from_value(cfg).unwrap_or_default();
    let entries = normalized_models_map(cfg);
    if let Some(ref want) = opts.target_model {
        if !entries.iter().any(|(n, _)| n == want) {
            return Err(FindError::new(
                format!("model '{want}' is not configured"),
                2,
            ));
        }
    }

    let mut diffs: Vec<ModelHarvestDiff> = Vec::new();
    let mut gguf_headers_scanned = 0usize;
    let mut changed_models = 0usize;

    for (name, raw_spec) in entries {
        if opts
            .target_model
            .as_deref()
            .is_some_and(|want| want != name.as_str())
        {
            continue;
        }
        let spec: ModelSpec = serde_json::from_value(raw_spec.clone()).unwrap_or_default();
        let existing_facets = spec.facets.clone();
        let existing_mods = spec.modalities.clone();

        let mut sources_used = vec!["config_spec".to_string()];
        let base_harvest = harvest_from_model_spec(&name, &spec);
        let mut facets = existing_facets.clone();
        for f in base_harvest.facets {
            push_unique_str(&mut facets, f);
        }
        let mut modalities = existing_mods.clone();
        for m in base_harvest.modalities {
            push_unique_str(&mut modalities, m);
        }
        let mut base_model = spec.base_model.clone().or(base_harvest.base_model);
        let mut is_lora = base_harvest.is_lora || spec.adapter_of.is_some();
        let mut quant_quality = base_harvest.quant_quality;

        let mmproj_disabled = spec
            .preset
            .get("no-mmproj")
            .is_some_and(|v| v == &Value::Bool(true) || v.as_str() == Some("true"));

        let mut gguf_inspected = false;
        let mut has_mmproj_on_disk = false;
        if let Some((gguf_path, has_mmproj)) = probe_cached_gguf_path(&spec) {
            has_mmproj_on_disk = has_mmproj;
            if has_mmproj && !mmproj_disabled {
                push_unique_str(&mut modalities, "image_in".to_string());
                push_unique_str(&mut facets, "vision/understanding/vqa".to_string());
            }
            if let Some(gmeta) = extract_gguf_model_meta(&gguf_path) {
                gguf_inspected = true;
                gguf_headers_scanned += 1;
                sources_used.push("gguf_header".to_string());
                let gh = harvest_from_gguf_meta(&gmeta);
                for f in gh.facets {
                    push_unique_str(&mut facets, f);
                }
                for m in gh.modalities {
                    if mmproj_disabled && (m == "image_in" || m == "gui_grounding") {
                        continue;
                    }
                    push_unique_str(&mut modalities, m);
                }
                if base_model.is_none() {
                    base_model = gh.base_model;
                }
                if gh.is_lora {
                    is_lora = true;
                }
                if quant_quality.is_none() {
                    quant_quality = gh.quant_quality;
                }
            }
        }

        if opts.remote {
            if let Some(repo) = extract_hf_repo_slug(spec.source.as_deref()) {
                if check_hf_repo_provenance(repo, &typed_cfg.router.discovery).is_ok() {
                    if let Ok(detail) = fetch_details(repo) {
                        sources_used.push("huggingface_card".to_string());
                        let hh = harvest_from_hf_detail(&detail);
                        for f in hh.facets {
                            push_unique_str(&mut facets, f);
                        }
                        for m in hh.modalities {
                            if mmproj_disabled && (m == "image_in" || m == "gui_grounding") {
                                continue;
                            }
                            push_unique_str(&mut modalities, m);
                        }
                        if base_model.is_none() {
                            base_model = hh.base_model;
                        }
                        if hh.is_lora {
                            is_lora = true;
                        }
                        if quant_quality.is_none() {
                            quant_quality = hh.quant_quality;
                        }
                    }
                }
            }
        }

        let adapter_of = spec
            .adapter_of
            .clone()
            .or_else(|| is_lora.then(|| base_model.clone()).flatten());

        // Fixed-point normalization so a second harvest pass on the saved config
        // is guaranteed idempotent (`changed_models == 0`).
        let mut converged_spec = spec.clone();
        converged_spec.facets = facets.clone();
        converged_spec.modalities = modalities.clone();
        converged_spec.base_model = base_model.clone();
        converged_spec.adapter_of = adapter_of.clone();
        let converged = harvest_from_model_spec(&name, &converged_spec);
        for f in converged.facets {
            push_unique_str(&mut facets, f);
        }
        for m in converged.modalities {
            if mmproj_disabled && (m == "image_in" || m == "gui_grounding") {
                continue;
            }
            push_unique_str(&mut modalities, m);
        }

        let added_facets: Vec<String> = facets
            .iter()
            .filter(|f| !existing_facets.contains(f))
            .cloned()
            .collect();
        let added_modalities: Vec<String> = modalities
            .iter()
            .filter(|m| !existing_mods.contains(m))
            .cloned()
            .collect();
        let bm_changed = base_model.is_some() && base_model != spec.base_model;
        let ad_changed = adapter_of.is_some() && adapter_of != spec.adapter_of;
        let changed =
            !added_facets.is_empty() || !added_modalities.is_empty() || bm_changed || ad_changed;

        if changed {
            changed_models += 1;
            if opts.apply {
                if let Some(m_obj) = cfg
                    .get_mut("models")
                    .and_then(Value::as_object_mut)
                    .and_then(|m| m.get_mut(&name))
                    .and_then(Value::as_object_mut)
                {
                    if !facets.is_empty() {
                        m_obj.insert("facets".to_string(), json!(facets));
                    }
                    if !modalities.is_empty() {
                        m_obj.insert("modalities".to_string(), json!(modalities));
                    }
                    if let Some(ref bm) = base_model {
                        m_obj.insert("base_model".to_string(), json!(bm));
                    }
                    if let Some(ref ad) = adapter_of {
                        m_obj.insert("adapter_of".to_string(), json!(ad));
                    }
                }
            }
        }

        diffs.push(ModelHarvestDiff {
            name,
            source: spec.source,
            gguf_inspected,
            has_mmproj_on_disk,
            sources_used,
            facets,
            added_facets,
            modalities,
            added_modalities,
            base_model,
            adapter_of,
            quant_quality,
            changed,
        });
    }

    Ok(HarvestReport {
        dry_run: !opts.apply,
        remote_queried: opts.remote,
        total_models: diffs.len(),
        changed_models,
        gguf_headers_scanned,
        models: diffs,
    })
}

/// Run the local GGUF + optional registry harvest against `<state_dir>/config.json`.
pub fn plan_and_apply_harvest(
    state_dir: &Path,
    opts: &HarvestOpts,
) -> Result<HarvestReport, FindError> {
    let mut cfg = load_state_config(state_dir);
    let report = harvest_into_config_value(&mut cfg, opts)?;
    if opts.apply && report.changed_models > 0 {
        save_config_with_backup(state_dir, &cfg)?;
    }
    Ok(report)
}

pub async fn cmd_harvest(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    if argv.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        println!("{HARVEST_USAGE}");
        return Ok(0);
    }
    let mut opts = HarvestOpts::default();
    let mut as_json = false;
    for arg in argv {
        match arg.as_str() {
            "--apply" => opts.apply = true,
            "--remote" => opts.remote = true,
            "--json" => as_json = true,
            a if a.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {a}"), 2));
            }
            pos => {
                if opts.target_model.is_some() {
                    return Err(FindError::new(format!("unexpected arg {pos}"), 2));
                }
                opts.target_model = Some(pos.to_string());
            }
        }
    }

    let dir = state_dir.to_path_buf();
    let opts_run = opts.clone();
    let report = tokio::task::spawn_blocking(move || plan_and_apply_harvest(&dir, &opts_run))
        .await
        .map_err(|e| FindError::new(format!("harvest task failed: {e}"), 1))??;

    if opts.apply && report.changed_models > 0 && !as_json {
        notify_gateway(state_dir).await;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(0);
    }

    let mode_lbl = if report.dry_run {
        "dry-run (pass --apply to update config.json)"
    } else {
        "applied to config.json"
    };
    println!(
        "llm-find harvest: {} model(s) inspected, {} GGUF header(s) scanned, {} with updates [{}]",
        report.total_models, report.gguf_headers_scanned, report.changed_models, mode_lbl
    );
    for m in &report.models {
        let mark = if m.changed { "+" } else { "=" };
        let gguf_tag = if m.gguf_inspected { "gguf:ok" } else { "spec" };
        println!(
            "  {mark} {:<22} [{:<7}] mods=[{}] facets=[{}]",
            m.name,
            gguf_tag,
            m.modalities.join(","),
            m.facets.join(", ")
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_minimal_gguf(path: &Path, name: &str, tag: &str) {
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"GGUF");
        buf.extend_from_slice(&3u32.to_le_bytes()); // version 3
        buf.extend_from_slice(&0u64.to_le_bytes()); // tensor_count = 0
        buf.extend_from_slice(&3u64.to_le_bytes()); // kv_count = 3

        let push_str = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        // 1. general.name = name
        push_str(&mut buf, "general.name");
        buf.extend_from_slice(&8u32.to_le_bytes());
        push_str(&mut buf, name);
        // 2. general.quantized_by = Unsloth
        push_str(&mut buf, "general.quantized_by");
        buf.extend_from_slice(&8u32.to_le_bytes());
        push_str(&mut buf, "Unsloth");
        // 3. general.tags = [tag]
        push_str(&mut buf, "general.tags");
        buf.extend_from_slice(&9u32.to_le_bytes()); // array
        buf.extend_from_slice(&8u32.to_le_bytes()); // elem = string
        buf.extend_from_slice(&1u64.to_le_bytes()); // len = 1
        push_str(&mut buf, tag);

        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(&buf).unwrap();
    }

    #[test]
    fn harvest_scans_local_gguf_header_dry_runs_and_applies_to_config() {
        let tmp = std::env::temp_dir().join(format!(
            "locaility-harvest-test-{}-{}",
            std::process::id(),
            crate::monitor::now_epoch()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let gguf_path = tmp.join("OpenUSD-Coder-UD-Q4_K_XL.gguf");
        write_minimal_gguf(&gguf_path, "OpenUSD-Rust-Coder", "openusd");

        let cfg = json!({
            "schema_version": 1,
            "models": {
                "usd-local": {
                    "source": gguf_path.to_string_lossy(),
                    "memory_gib": 8.5,
                    "roles": ["code"]
                }
            }
        });
        std::fs::write(
            tmp.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        // 1. Dry-run leaves config.json untouched while reporting added facets.
        let dry = plan_and_apply_harvest(&tmp, &HarvestOpts::default()).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.gguf_headers_scanned, 1);
        assert_eq!(dry.changed_models, 1);
        let row = &dry.models[0];
        assert!(row.gguf_inspected);
        assert!(row.facets.iter().any(|f| f == "spatial-3d/scene/openusd"));
        assert!(row.facets.iter().any(|f| f == "code/systems/rust"));
        assert_eq!(row.quant_quality.as_deref(), Some("unsloth_dynamic_2"));

        let on_disk_before: Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap())
                .unwrap();
        assert!(on_disk_before["models"]["usd-local"]
            .get("facets")
            .is_none());

        // 2. Apply writes facets & modalities and second pass reports changed_models == 0.
        let applied = plan_and_apply_harvest(
            &tmp,
            &HarvestOpts {
                apply: true,
                ..HarvestOpts::default()
            },
        )
        .unwrap();
        assert!(!applied.dry_run);
        assert_eq!(applied.changed_models, 1);

        let on_disk_after: Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.join("config.json")).unwrap())
                .unwrap();
        assert!(on_disk_after["models"]["usd-local"]["facets"]
            .as_array()
            .unwrap()
            .contains(&json!("spatial-3d/scene/openusd")));

        let second = plan_and_apply_harvest(&tmp, &HarvestOpts::default()).unwrap();
        assert_eq!(second.changed_models, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
