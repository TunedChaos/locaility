// gateway/src/finder/media_lora.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native `llm-find get` helpers for managed generative media runtimes
//! (`whispercpp` GGML/GGUF ASR, `sdcpp` diffusion GGUF) and hot-mounted GGUF
//! LoRA adapters (`--adapter-of` + `--lora-scale`).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::{json, Value};

use crate::finder::actions::{gguf_files, quant_size, tool_files};
use crate::finder::estimate::{FitResult, MemEstimate, ParamsInfo, SlotBudget};
use crate::finder::get::GetRequest;
use crate::finder::hf::{pick_quant, pick_quant_by_estimate, quant_groups, tool_size};
use crate::finder::{FindError, GIB};
use crate::runtime::engines::{canonical_runtime, RT_SDCPP, RT_WHISPERCPP};

pub type PlanArtifacts = (
    Option<String>,
    u64,
    Vec<String>,
    Option<MemEstimate>,
    Option<FitResult>,
);

#[allow(clippy::too_many_arguments)]
pub fn resolve_get_plan_artifacts(
    req: &GetRequest,
    kind: &str,
    cap: &str,
    requested_rt: Option<&str>,
    siblings: &[Value],
    params: &ParamsInfo,
    slots: &[SlotBudget],
    kv_factor: f64,
    ram_free_gib: f64,
    budget_gib: f64,
    ctx: usize,
) -> Result<PlanArtifacts, FindError> {
    if kind != "gguf" {
        let fl = tool_files(siblings, &req.includes);
        if fl.is_empty() {
            return Err(FindError::new(
                format!(
                    "no weight files found in {} (only .gguf and .safetensors are allowed)",
                    req.repo
                ),
                2,
            ));
        }
        return Ok((None, tool_size(siblings), fl, None, None));
    }
    if requested_rt == Some(RT_WHISPERCPP) {
        let (q, sz, fl) = select_media_or_fallback_gguf(
            siblings,
            requested_rt,
            req.quant.as_deref(),
            &req.includes,
        )
        .map_err(|e| FindError::new(e, 2))?
        .ok_or_else(|| FindError::new(format!("no whisper weights in {}", req.repo), 2))?;
        return Ok((Some(q), sz, fl, None, None));
    }
    let (groups, _) = quant_groups(siblings);
    let picked = if !req.includes.is_empty() {
        None
    } else if let Some(ref q) = req.quant {
        let sz = quant_size(siblings, q);
        if sz == 0 {
            None
        } else {
            let mut one = std::collections::BTreeMap::new();
            one.insert(q.clone(), sz);
            pick_quant_by_estimate(&one, params, slots, kv_factor, ram_free_gib, ctx)
        }
    } else {
        pick_quant_by_estimate(&groups, params, slots, kv_factor, ram_free_gib, ctx)
    };
    if let Some((q, sz, _, e, fr)) = picked {
        let fl = gguf_files(siblings, &q, cap == "vision");
        Ok((Some(q), sz, fl, Some(e), Some(fr)))
    } else if req.includes.is_empty()
        && req.quant.is_none()
        && pick_quant(&groups, (budget_gib * GIB) as u64).is_some()
    {
        let (q, sz, _) = pick_quant(&groups, (budget_gib * GIB) as u64).unwrap();
        let fl = gguf_files(siblings, &q, cap == "vision");
        Ok((Some(q), sz, fl, None, None))
    } else if let Some((q, sz, fl)) =
        select_media_or_fallback_gguf(siblings, requested_rt, req.quant.as_deref(), &req.includes)
            .map_err(|e| FindError::new(e, 2))?
    {
        Ok((Some(q), sz, fl, None, None))
    } else if let Some(ref q) = req.quant {
        Err(FindError::new(
            format!("quant '{q}' not found in {}", req.repo),
            2,
        ))
    } else {
        Err(FindError::new(format!("no gguf files in {}", req.repo), 2))
    }
}

/// Normalize an optional `--runtime` value (`whispercpp`, `sdcpp`, `llamacpp`, `vllm`, etc.).
pub fn normalize_requested_runtime(raw: Option<&str>) -> Result<Option<&'static str>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    canonical_runtime(trimmed).map(Some).ok_or_else(|| {
        format!(
            "unknown --runtime '{trimmed}' (expected llamacpp, whispercpp, sdcpp, vllm, ik_llamacpp, bitnet, mlx, or static)"
        )
    })
}

/// True when `filename` is a safe `whisper.cpp` `ggml-*.bin` weight filename
/// explicitly permitted under `--runtime whispercpp`.
pub fn is_allowed_whisper_ggml_bin(filename: &str, runtime: Option<&str>) -> bool {
    if runtime != Some(RT_WHISPERCPP) {
        return false;
    }
    let trimmed = filename.trim();
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\0') {
        return false;
    }
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    base.starts_with("ggml-") && base.ends_with(".bin")
}

/// Verify on disk that a downloaded `whisper.cpp` `ggml-*.bin` file starts with
/// the 4-byte C GGML magic (`b"lmgg"`, `b"ggml"`, or `b"ggjt"`) and is NOT a
/// Python pickle (`0x80`) or PyTorch ZIP (`b"PK"`).
pub fn verify_ggml_bin_magic(path: &Path) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .len();
    if len < 4 {
        return Err(format!(
            "GGML binary '{}' is truncated ({len} bytes < 4)",
            path.display()
        ));
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| format!("cannot read GGML magic from {}: {e}", path.display()))?;
    if magic[0] == 0x80 || magic.starts_with(b"PK") {
        return Err(
            "disallowed pickle or PyTorch ZIP archive masquerading as ggml-*.bin".to_string(),
        );
    }
    if matches!(&magic, b"lmgg" | b"ggml" | b"ggjt") {
        Ok(())
    } else {
        Err(format!(
            "unrecognized GGML magic {:02x?} (expected C GGML tensor header)",
            magic
        ))
    }
}

/// Extract a concise quant/variant label from a `ggml-<variant>.bin` or single `.gguf` filename.
fn extract_media_variant_label(filename: &str) -> String {
    let base = filename.rsplit('/').next().unwrap_or(filename);
    let stem = base
        .strip_suffix(".gguf")
        .or_else(|| base.strip_suffix(".GGUF"))
        .or_else(|| base.strip_suffix(".bin"))
        .or_else(|| base.strip_suffix(".BIN"))
        .unwrap_or(base);
    let stripped = stem
        .strip_prefix("ggml-")
        .or_else(|| stem.strip_prefix("GGML-"))
        .unwrap_or(stem);
    let cleaned: String = stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(24)
        .collect();
    if cleaned.len() >= 2 {
        cleaned
    } else {
        "default".to_string()
    }
}

/// Select artifact files from HF `siblings` for `whispercpp` (`ggml-*.bin` or `.gguf`)
/// or fallback single-file / non-standard-quant `.gguf` repositories (such as SDXL-Turbo
/// or GGUF LoRA adapters) when standard LLM `quant_groups` has no match.
pub fn select_media_or_fallback_gguf(
    siblings: &[Value],
    runtime: Option<&str>,
    quant_req: Option<&str>,
    includes: &[String],
) -> Result<Option<(String, u64, Vec<String>)>, String> {
    let entries: Vec<(&str, u64)> = siblings
        .iter()
        .filter_map(|s| {
            let rfn = s.get("rfilename").and_then(Value::as_str)?;
            let sz = s.get("size").and_then(Value::as_u64).unwrap_or(0);
            Some((rfn, sz))
        })
        .collect();

    if runtime == Some(RT_WHISPERCPP) {
        let pool: Vec<(&str, u64)> = entries
            .iter()
            .copied()
            .filter(|(n, _)| {
                n.to_ascii_lowercase().ends_with(".gguf")
                    || is_allowed_whisper_ggml_bin(n, Some(RT_WHISPERCPP))
            })
            .collect();
        if pool.is_empty() {
            return Err("no ggml-*.bin or .gguf ASR weights found in repository".to_string());
        }
        let chosen = pick_best_candidate(
            &pool,
            quant_req,
            includes,
            &[
                "ggml-large-v3-turbo-q5_0.bin",
                "ggml-large-v3-turbo-q8_0.bin",
                "ggml-base.en-q8_0.bin",
                "ggml-base-q8_0.bin",
            ],
        )?;
        let label = quant_req
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| extract_media_variant_label(chosen.0));
        return Ok(Some((label, chosen.1, vec![chosen.0.to_string()])));
    }

    let ggufs: Vec<(&str, u64)> = entries
        .into_iter()
        .filter(|(n, _)| {
            let low = n.to_ascii_lowercase();
            low.ends_with(".gguf") && !low.contains("mmproj")
        })
        .collect();
    if ggufs.is_empty() {
        return Ok(None);
    }
    let chosen = pick_best_candidate(
        &ggufs,
        quant_req,
        includes,
        &["q4_k_m", "q4_0", "q4_1", "q5_1", "q8_0", "f16"],
    )?;
    let label = quant_req
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| extract_media_variant_label(chosen.0));
    Ok(Some((label, chosen.1, vec![chosen.0.to_string()])))
}

fn pick_best_candidate<'a>(
    pool: &[(&'a str, u64)],
    quant_req: Option<&str>,
    includes: &[String],
    prefs: &[&str],
) -> Result<(&'a str, u64), String> {
    if !includes.is_empty() {
        for inc in includes {
            let low = inc.trim().to_ascii_lowercase();
            if let Some(hit) = pool.iter().copied().find(|(n, _)| {
                n.to_ascii_lowercase() == low || n.to_ascii_lowercase().ends_with(&low)
            }) {
                return Ok(hit);
            }
        }
        return Err(format!(
            "requested --include '{}' not found among repository weight files",
            includes.join(", ")
        ));
    }
    if let Some(q) = quant_req.map(str::trim).filter(|s| !s.is_empty()) {
        let q_low = q.to_ascii_lowercase();
        if let Some(hit) = pool
            .iter()
            .copied()
            .find(|(n, _)| n.to_ascii_lowercase().contains(&q_low))
        {
            return Ok(hit);
        }
        return Err(format!("variant '{q}' not found in repository"));
    }
    for pref in prefs {
        let p_low = pref.to_ascii_lowercase();
        if let Some(hit) = pool
            .iter()
            .copied()
            .find(|(n, _)| n.to_ascii_lowercase().contains(&p_low))
        {
            return Ok(hit);
        }
    }
    Ok(pool[0])
}

/// Validate `--adapter-of <BASE>` against configured models (or `<org>/<repo>` slug)
/// and return the combined `base_memory_gib + adapter_gib` slot memory requirement
/// when `<BASE>` is a configured local model alias.
pub fn validate_and_estimate_lora_base(
    cfg: &Value,
    target_name: &str,
    adapter_of: &str,
    adapter_bytes: u64,
) -> Result<Option<f64>, String> {
    let base = adapter_of.trim();
    if base.is_empty() {
        return Err(
            "--adapter-of requires a non-empty base model alias or <org>/<repo>".to_string(),
        );
    }
    if base == target_name {
        return Err(format!(
            "--adapter-of '{base}' cannot reference the adapter's own model name"
        ));
    }
    let adapter_gib = (adapter_bytes as f64 / GIB).max(0.15);
    if let Some(base_entry) = cfg
        .get("models")
        .and_then(Value::as_object)
        .and_then(|m| m.get(base))
    {
        let base_mem = base_entry
            .get("memory_gib")
            .and_then(Value::as_f64)
            .or_else(|| base_entry.get("size_gib").and_then(Value::as_f64))
            .unwrap_or(0.0);
        if base_mem > 0.0 {
            return Ok(Some(base_mem + adapter_gib));
        }
        return Ok(None);
    }
    if base.contains('/') && !base.contains("..") && !base.contains("://") {
        return Ok(None);
    }
    Err(format!(
        "--adapter-of '{base}' is not a configured model alias in config.json (and not an <org>/<repo> slug)"
    ))
}

/// Stamp optional `runtime`, `adapter_of`, `lora_scale`, and media modalities onto
/// a newly registered `cfg["models"][name]` JSON object.
pub fn apply_media_lora_registration_fields(
    entry: &mut Value,
    runtime: Option<&str>,
    adapter_of: Option<&str>,
    lora_scale: Option<f64>,
) {
    let Some(obj) = entry.as_object_mut() else {
        return;
    };
    if let Some(rt) = runtime.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("runtime".to_string(), json!(rt));
        let mut mods: Vec<String> = obj
            .get("modalities")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if rt == RT_WHISPERCPP {
            for req_m in ["audio_in", "text"] {
                if !mods.iter().any(|m| m == req_m) {
                    mods.push(req_m.to_string());
                }
            }
        } else if rt == RT_SDCPP {
            mods.retain(|m| m != "text");
            if !mods.iter().any(|m| m == "image_out") {
                mods.push("image_out".to_string());
            }
        }
        if !mods.is_empty() {
            obj.insert("modalities".to_string(), json!(mods));
        }
    }
    if let Some(base) = adapter_of.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("adapter_of".to_string(), json!(base));
    }
    if let Some(scale) = lora_scale.filter(|v| v.is_finite() && *v > 0.0) {
        obj.insert(
            "lora_scale".to_string(),
            json!((scale * 10000.0).round() / 10000.0),
        );
    }
}

/// Harvest GGUF header facets/modalities from the first verified weight artifact in the hub cache.
pub fn harvest_cached_gguf_facets(
    repo: &str,
    first_rel: &str,
    facets: &mut Vec<String>,
    modalities: &mut Vec<String>,
) {
    let hub = crate::runtime::hf_hub_dir().join(format!("models--{}", repo.replace('/', "--")));
    let Ok(snaps) = std::fs::read_dir(hub.join("snapshots")) else {
        return;
    };
    for snap in snaps.flatten() {
        let cand = snap.path().join(first_rel);
        if let Some(gmeta) = crate::finder::gguf_header::extract_gguf_model_meta(&cand) {
            let gh = crate::facets::harvest_from_gguf_meta(&gmeta);
            for f in gh.facets {
                if !facets.contains(&f) {
                    facets.push(f);
                }
            }
            for m in gh.modalities {
                if !modalities.contains(&m) {
                    modalities.push(m);
                }
            }
            break;
        }
    }
}

/// Write per-weight license sidecar files next to every verified artifact in the hub snapshot.
pub fn write_verified_license_sidecars(
    name: &str,
    repo: &str,
    pinned_revision: Option<&str>,
    verified_digests: &std::collections::BTreeMap<String, String>,
    resolved_license: &crate::licensing::ResolvedModelLicense,
) -> Result<(), crate::finder::FindError> {
    let snaps_dir = crate::runtime::hf_hub_dir()
        .join(crate::finder::actions::repo_slug(repo))
        .join("snapshots");
    let mut snap_dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(rev) = pinned_revision {
        let p = snaps_dir.join(rev);
        if p.is_dir() {
            snap_dirs.push(p);
        }
    }
    if let Ok(rd) = std::fs::read_dir(&snaps_dir) {
        for d in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            if !snap_dirs.contains(&d) {
                snap_dirs.push(d);
            }
        }
    }
    for (rel, sha) in verified_digests {
        if let Some(weight_file) = snap_dirs
            .iter()
            .map(|snap| snap.join(rel))
            .find(|p| p.is_file())
        {
            let sc = crate::licensing::WeightLicenseSidecar::new(
                name,
                Some(repo.to_string()),
                pinned_revision.map(str::to_string),
                Some(sha.clone()),
                resolved_license.clone(),
            );
            crate::licensing::write_weight_sidecar(&weight_file, &sc).map_err(|e| {
                crate::finder::FindError::new(format!("license sidecar write failed: {e}"), 9)
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn ggml_bin_magic_accepts_c_ggml_and_rejects_pickle_or_zip() {
        let dir = std::env::temp_dir().join(format!("locaility-ggml-magic-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let ok_path = dir.join("ggml-base.en-q8_0.bin");
        File::create(&ok_path)
            .unwrap()
            .write_all(b"lmgg\x01\x00\x00\x00")
            .unwrap();
        assert!(verify_ggml_bin_magic(&ok_path).is_ok());

        let pickle_path = dir.join("pytorch_model.bin");
        File::create(&pickle_path)
            .unwrap()
            .write_all(b"\x80\x04\x95\x10\x00")
            .unwrap();
        assert!(verify_ggml_bin_magic(&pickle_path).is_err());

        let zip_path = dir.join("archive.bin");
        File::create(&zip_path)
            .unwrap()
            .write_all(b"PK\x03\x04\x14\x00")
            .unwrap();
        assert!(verify_ggml_bin_magic(&zip_path).is_err());

        assert!(is_allowed_whisper_ggml_bin(
            "ggml-large-v3-turbo-q5_0.bin",
            Some("whispercpp")
        ));
        assert!(!is_allowed_whisper_ggml_bin(
            "pytorch_model.bin",
            Some("whispercpp")
        ));
        assert!(!is_allowed_whisper_ggml_bin(
            "ggml-large-v3-turbo-q5_0.bin",
            None
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selects_whisper_ggml_and_validates_lora_base_memory() {
        let siblings = json!([
            {"rfilename": "README.md", "size": 1200},
            {"rfilename": "ggml-base.en-q8_0.bin", "size": 81_000_000u64},
            {"rfilename": "ggml-large-v3-turbo-q5_0.bin", "size": 574_000_000u64}
        ]);
        let picked = select_media_or_fallback_gguf(
            siblings.as_array().unwrap(),
            Some("whispercpp"),
            Some("base.en-q8_0"),
            &[],
        )
        .unwrap()
        .unwrap();
        assert_eq!(picked.2, vec!["ggml-base.en-q8_0.bin".to_string()]);

        let cfg = json!({
            "models": {
                "qwen": { "memory_gib": 18.0, "size_gib": 15.43 }
            }
        });
        let combined =
            validate_and_estimate_lora_base(&cfg, "qwen-lora", "qwen", 512 * 1024 * 1024).unwrap();
        assert!((combined.unwrap() - 18.5).abs() < 0.05);
        assert!(validate_and_estimate_lora_base(&cfg, "qwen-lora", "missing-base", 1024).is_err());
    }
}
