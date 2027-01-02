// gateway/src/finder/get.rs
//! Core `llm-find get` pipeline: guards, supply-chain provenance/format/GGUF checks,
//! download, verification, and registration for both gguf models and tool recipes.
//! Deliberately print-free: every display string comes back in `GetOutcome` so CLI
//! text output and MCP JSON share the same pipeline cleanly.

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use crate::clock;
use crate::config::Config;
use crate::finder::actions::{
    acquire_download_lock, derive_name, hf_cmd_argv_rev, hf_cmd_display_rev, load_state_config,
    log_download, machine_state, name_taken, notify_gateway_msg, queue_pending, register_gguf,
    repo_slug, run_download_cmd, sync_harness_msg, verify_files_and_hygiene, LogDownloadArgs,
    RegisterGgufArgs,
};
use crate::finder::estimate::parse_params;
use crate::finder::hf::{fetch_details, load_catalog};
use crate::finder::tool_recipe::{register_tool, run_tool_steps, tool_steps, RegisterToolArgs};
use crate::finder::trust::{
    check_hf_repo_provenance, extract_expected_sha256, resolve_pinned_revision,
    validate_plan_files, ProvenanceStatus,
};
use crate::finder::{fmt_gib, FindError, GIB};
use crate::planner::DEFAULT_CONTEXT;
use crate::runtime;

/// Everything `llm-find get` can be told, after CLI or MCP argument parsing.
#[derive(Debug, Clone, Default)]
pub struct GetRequest {
    pub repo: String,
    pub capability: String,
    pub quant: Option<String>,
    pub name: Option<String>,
    pub ctx: Option<usize>,
    pub slot: Option<String>,
    pub agent: Option<String>,
    pub download: bool,
    pub now: bool,
    pub schedule: bool,
    /// Explicit user confirmation (`--yes`) for the download policy.
    pub yes: bool,
    pub max_gb: Option<f64>,
    pub includes: Vec<String>,
    pub pip: Option<String>,
    pub python: String,
    pub run: Option<String>,
    /// Optional explicit commit SHA (`--revision`) overriding HF `detail["sha"]`.
    pub revision: Option<String>,
    /// Explicit confirmation (`--allow-unverified-org`) for non-allowlisted HF namespaces.
    pub allow_unverified_org: bool,
    /// Explicit acknowledgement (`--accept-license`) for restricted/community/non-commercial upstream model terms.
    pub accept_license: bool,
    /// Allow interactive `[y/N]` terminal prompting when invoked from a human CLI TTY (`false` for HTTP/MCP/JSON).
    pub allow_tty_prompt: bool,
    /// Optional managed runtime override (`whispercpp`, `sdcpp`, `llamacpp`, `vllm`, etc.).
    pub runtime: Option<String>,
    /// Optional base model alias (or `<org>/<repo>`) when registering a hot-mounted GGUF LoRA adapter.
    pub adapter_of: Option<String>,
    /// Optional positive LoRA adapter scaling weight (`> 0.0`).
    pub lora_scale: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedItem {
    pub code: i32,
    pub message: String,
}

/// Structured result of the `get` pipeline.
#[derive(Debug, Clone)]
pub struct GetOutcome {
    pub code: i32,
    pub repo: String,
    pub capability: String,
    pub kind: String,
    pub name: String,
    pub quant: Option<String>,
    pub size_bytes: u64,
    pub files: Vec<String>,
    pub blocked: Vec<BlockedItem>,
    pub commands: Vec<String>,
    pub scheduled: bool,
    pub scheduled_msg: Option<String>,
    pub downloaded: bool,
    pub registered: bool,
    pub registered_msg: Option<String>,
    pub run_cmd: Option<String>,
    pub harness_msg: Option<String>,
    pub notify_msg: Option<String>,
    pub profile_matched: Option<String>,
    pub profile_contribute_hint: Option<String>,
    pub est_memory_gib: Option<f64>,
    pub memory_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_margin_gib: f64,
    pub quiet_hours: String,
    pub inside_quiet: bool,
    pub large_download_gib: f64,
    pub download_running: bool,
    pub pinned_revision: Option<String>,
    pub unverified_namespace: bool,
    pub provenance_warning: Option<String>,
    pub resolved_license: Option<crate::licensing::ResolvedModelLicense>,
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    pub fit_mode: Option<String>,
    pub fit_slot: Option<String>,
}

impl GetOutcome {
    /// Structured JSON result for MCP `locaility_find_get` and `--json` consumers.
    pub fn to_json(&self) -> Value {
        let size_gib = ((self.size_bytes as f64 / GIB) * 100.0).round() / 100.0;
        let disk_before = (self.disk_free_gib * 100.0).round() / 100.0;
        let disk_after = ((self.disk_free_gib - (self.size_bytes as f64 / GIB)).max(0.0) * 100.0)
            .round()
            / 100.0;
        let mem_est = self
            .est_memory_gib
            .map(|v| (v * 100.0).round() / 100.0)
            .unwrap_or(size_gib);
        let slot_budget = (self.memory_budget_gib * 100.0).round() / 100.0;
        let mut val = json!({
            "repo": self.repo,
            "capability": self.capability,
            "kind": self.kind,
            "name": self.name,
            "quant": self.quant,
            "size_gib": size_gib,
            "download_size_gib": size_gib,
            "download_size_bytes": self.size_bytes,
            "memory_estimate_gib": mem_est,
            "slot_budget_gib": slot_budget,
            "disk_free_before_gib": disk_before,
            "disk_free_after_gib": disk_after,
            "disk_margin_gib": (self.disk_margin_gib * 100.0).round() / 100.0,
            "quiet_hours": self.quiet_hours,
            "inside_quiet": self.inside_quiet,
            "large_download_gib": self.large_download_gib,
            "download_running": self.download_running,
            "fits": self.blocked.is_empty(),
            "files": self.files,
            "blocked": self.blocked,
            "commands": self.commands,
            "downloaded": self.downloaded,
            "scheduled": self.scheduled,
            "registered": self.registered,
            "dry_run": self.code == 0 && !self.downloaded && !self.scheduled,
            "run": self.run_cmd,
            "profile_matched": self.profile_matched,
            "profile_contribute_hint": self.profile_contribute_hint,
        });
        if let Some(ref rev) = self.pinned_revision {
            val["pinned_revision"] = json!(rev);
        }
        if self.unverified_namespace {
            val["unverified_namespace"] = json!(true);
        }
        if let Some(ref warn) = self.provenance_warning {
            val["provenance_warning"] = json!(warn);
        }
        if let Some(ref lic) = self.resolved_license {
            val["licensing"] = json!(lic);
        }
        if let Some(ref fm) = self.fit_mode {
            val["fit_mode"] = json!(fm);
        }
        if let Some(ref fs) = self.fit_slot {
            val["fit_slot"] = json!(fs);
        }
        if let Some(ref hints) = self.harness_hints {
            val["harness_hints"] = json!(hints);
        }
        val
    }
}

/// Run the whole `get` pipeline.
pub async fn execute_get(req: &GetRequest, state_dir: &Path) -> Result<GetOutcome, FindError> {
    let mut cfg = load_state_config(state_dir);
    let parsed_cfg = Config::from_value(&cfg).unwrap_or_default();
    let trust_cfg = &parsed_cfg.router.discovery;

    // Supply-chain guard 0: validate repo identifier and publisher provenance first.
    let prov = check_hf_repo_provenance(&req.repo, trust_cfg).map_err(|e| FindError::new(e, 2))?;
    let (unverified_namespace, provenance_warning) = match prov {
        ProvenanceStatus::Trusted { .. } => (false, None),
        ProvenanceStatus::Unverified { warning, .. } => (true, Some(warning)),
    };

    let (caps, recipes) = load_catalog(state_dir)?;
    let cap = req.capability.as_str();
    let synth_spec: Option<Value> = if caps.iter().any(|(k, _)| k == cap) {
        None
    } else if cap.contains('/') {
        crate::facets::resolve_freeform_facet(cap).and_then(|(fp, seed)| {
            (fp.as_str() != "general").then(|| {
                let pipe = seed
                    .as_ref()
                    .map_or("text-generation", |s| s.hf_pipeline.as_str());
                let kind_val = if matches!(
                    pipe,
                    "text-generation"
                        | "image-text-to-text"
                        | "feature-extraction"
                        | "text-ranking"
                        | "translation"
                ) {
                    "gguf"
                } else {
                    "tool"
                };
                json!({
                    "kind": kind_val,
                    "pipeline": pipe,
                    "desc": format!("hierarchical facet {}", fp.as_str()),
                })
            })
        })
    } else {
        None
    };
    let spec = caps
        .iter()
        .find(|(k, _)| k == cap)
        .map(|(_, v)| v)
        .or(synth_spec.as_ref())
        .ok_or_else(|| {
            let known: Vec<&str> = caps.iter().map(|(k, _)| k.as_str()).collect();
            FindError::new(
                format!("unknown capability '{cap}'. Known: {}", known.join(", ")),
                2,
            )
        })?;
    let requested_rt =
        crate::finder::media_lora::normalize_requested_runtime(req.runtime.as_deref())
            .map_err(|e| FindError::new(e, 2))?;
    if let Some(sc) = req.lora_scale {
        if !sc.is_finite() || sc <= 0.0 {
            return Err(FindError::new(
                "--lora-scale must be a finite number > 0.0",
                2,
            ));
        }
    }
    let kind = if requested_rt.is_some() || req.adapter_of.is_some() {
        "gguf"
    } else {
        spec.get("kind").and_then(Value::as_str).unwrap_or("gguf")
    };
    let date = clock::utc_today_iso();
    let name = req.name.clone().unwrap_or_else(|| derive_name(&req.repo));

    // Validate any explicit --include filenames before hitting remote APIs.
    for inc in &req.includes {
        if crate::finder::media_lora::is_allowed_whisper_ggml_bin(inc, requested_rt)
            || crate::finder::media_lora::is_allowed_piper_onnx_artifact(inc, requested_rt)
        {
            continue;
        }
        let low = inc.trim().to_ascii_lowercase();
        for bad in crate::finder::trust::DISALLOWED_ARTIFACT_EXTENSIONS {
            if low.ends_with(bad) {
                return Err(FindError::new(
                    format!(
                        "disallowed artifact format '{bad}' in --include '{inc}' (only .gguf and .safetensors weights are permitted)"
                    ),
                    2,
                ));
            }
        }
    }

    // guard 1: repo must exist and not be gated (fetch_details raises exit 3 otherwise)
    let detail = fetch_details(&req.repo)?;
    if detail
        .get("gated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(FindError::new(
            format!(
                "repo {} is gated; llm-find does not download gated models",
                req.repo
            ),
            3,
        ));
    }
    let pinned_revision = resolve_pinned_revision(req.revision.as_deref(), &detail)
        .map_err(|e| FindError::new(e, 2))?;

    let hf_card_lic = detail
        .pointer("/cardData/license")
        .and_then(Value::as_str)
        .or_else(|| detail.get("license").and_then(Value::as_str));
    let hf_tags: Vec<String> = detail
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let prof_cat = crate::profiles::Catalog::load(Some(state_dir));
    let matched_prof_spec = prof_cat
        .lookup(&name, None, Some(&req.repo))
        .map(|(_, s, _)| s);
    let mut profile_lics: Vec<&crate::licensing::ModelLicensing> = Vec::new();
    if let Some(lic) = matched_prof_spec.and_then(|s| s.licensing.as_ref()) {
        profile_lics.push(lic);
    }
    for tag in &hf_tags {
        if let Some(base_repo) = crate::licensing::registry::strip_base_model_tag(tag) {
            if let Some(lic) = prof_cat
                .lookup(base_repo, None, Some(base_repo))
                .and_then(|(_, s, _)| s.licensing.as_ref())
            {
                profile_lics.push(lic);
            }
        }
    }
    let resolved_license = crate::licensing::registry::intersect_model_licenses_multi(
        &req.repo,
        &profile_lics,
        hf_card_lic,
        &hf_tags,
        false,
    );
    let harness_hints = matched_prof_spec.and_then(|s| s.harness_hints.clone());

    // guard 2: the name must not collide with a configured model or tool
    if name_taken(&name, &cfg) {
        return Err(FindError::new(
            format!("name '{name}' is already taken (config models or tools)"),
            8,
        ));
    }

    let mut st = machine_state(&cfg, state_dir, req.max_gb);
    if let Some(ref want_slot) = req.slot {
        st.slots.retain(|s| &s.name == want_slot);
        if st.slots.is_empty() {
            return Err(FindError::new(format!("unknown slot '{want_slot}'"), 2));
        }
    }
    let budget_gib = req.max_gb.unwrap_or_else(|| {
        st.pooled_vram_budget_gib
            .unwrap_or(st.memory_budget_gib)
            .max(st.memory_budget_gib)
    });
    let siblings = detail
        .get("siblings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let params = parse_params(&req.repo, &detail);
    let ctx = req.ctx.unwrap_or(DEFAULT_CONTEXT);

    let recipe = recipes.get(cap).cloned().unwrap_or_default();
    let mut pip = req.pip.clone().filter(|s| !s.is_empty());
    let mut run_cmd = req.run.clone().filter(|s| !s.is_empty());
    let mut python = req.python.clone();
    if kind != "gguf" {
        if pip.is_none() {
            pip = recipe
                .get("pip")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if run_cmd.is_none() {
            run_cmd = recipe
                .get("run")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if (python.is_empty() || python == "python3") && runtime::which("uv").is_some() {
            if let Some(rp) = recipe.get("python").and_then(Value::as_str) {
                python = rp.to_string();
            }
        }
    }

    let (quant, size_bytes, files, est, fitres) =
        crate::finder::media_lora::resolve_get_plan_artifacts(
            req,
            kind,
            cap,
            requested_rt,
            siblings,
            &params,
            &st.slots,
            st.kv_factor,
            st.ram_free_gib,
            budget_gib,
            ctx,
        )?;

    // Enforce format allowlisting across all selected artifacts (permitting ggml-*.bin under whispercpp and .onnx/.onnx.json under piper).
    let non_whisper_files: Vec<String> = files
        .iter()
        .filter(|f| {
            !crate::finder::media_lora::is_allowed_whisper_ggml_bin(f, requested_rt)
                && !crate::finder::media_lora::is_allowed_piper_onnx_artifact(f, requested_rt)
        })
        .cloned()
        .collect();
    if !non_whisper_files.is_empty() {
        validate_plan_files(&non_whisper_files, kind != "gguf")
            .map_err(|e| FindError::new(e, 2))?;
    }
    let lora_combined_mem_gib = if let Some(ref base_ref) = req.adapter_of {
        crate::finder::media_lora::validate_and_estimate_lora_base(
            &cfg, &name, base_ref, size_bytes,
        )
        .map_err(|e| FindError::new(e, 2))?
    } else {
        None
    };

    let commands: Vec<String> = if kind == "gguf" {
        vec![hf_cmd_display_rev(
            &req.repo,
            &files,
            pinned_revision.as_deref(),
        )]
    } else {
        tool_steps(&name, &python, pip.as_deref(), &req.repo, &files, state_dir)
            .into_iter()
            .map(|s| s.display)
            .collect()
    };

    let size_gib = size_bytes as f64 / GIB;
    let mut blocked: Vec<BlockedItem> = Vec::new();
    // guard 3: memory budget
    if let Some(combined_gib) = lora_combined_mem_gib {
        if combined_gib > budget_gib {
            blocked.push(BlockedItem {
                code: 6,
                message: format!(
                    "combined base + LoRA memory {} GiB exceeds slot budget {} GiB",
                    fmt_gib(combined_gib),
                    fmt_gib(budget_gib)
                ),
            });
        }
    } else if let (Some(e), Some(fr)) = (&est, &fitres) {
        if !matches!(fr.fits.as_str(), "slot" | "sharded" | "offload") {
            blocked.push(BlockedItem {
                code: 6,
                message: format!("estimated {} GiB fits no slot", fmt_gib(e.total_gib)),
            });
        }
    } else if size_gib > budget_gib {
        blocked.push(BlockedItem {
            code: 6,
            message: format!(
                "size {} GiB exceeds memory budget {} GiB",
                fmt_gib(size_gib),
                fmt_gib(budget_gib)
            ),
        });
    }
    // guard 4: disk
    if size_gib + st.disk_margin_gib > st.disk_free_gib {
        blocked.push(BlockedItem {
            code: 5,
            message: format!(
                "not enough free disk: need {} GiB, {} GiB free",
                fmt_gib(size_gib + st.disk_margin_gib),
                fmt_gib(st.disk_free_gib)
            ),
        });
    }
    // guard 5: quiet hours
    if !(size_gib < st.large_download_gib || st.inside_quiet || req.now) {
        blocked.push(BlockedItem {
            code: 7,
            message: format!(
                "large download: run inside quiet hours ({}), pass --now, or --schedule",
                st.quiet_hours
            ),
        });
    }
    // guard 6: one download at a time
    if st.download_running {
        blocked.push(BlockedItem {
            code: 4,
            message: "another download is in progress".into(),
        });
    }

    let base = GetOutcome {
        code: 0,
        repo: req.repo.clone(),
        capability: cap.to_string(),
        kind: kind.to_string(),
        name: name.clone(),
        quant: quant.clone(),
        size_bytes,
        files: files.clone(),
        blocked,
        commands,
        scheduled: false,
        scheduled_msg: None,
        downloaded: false,
        registered: false,
        registered_msg: None,
        run_cmd: None,
        harness_msg: None,
        notify_msg: None,
        profile_matched: None,
        profile_contribute_hint: None,
        est_memory_gib: lora_combined_mem_gib.or_else(|| est.as_ref().map(|e| e.total_gib)),
        memory_budget_gib: budget_gib,
        disk_free_gib: st.disk_free_gib,
        disk_margin_gib: st.disk_margin_gib,
        quiet_hours: st.quiet_hours.clone(),
        inside_quiet: st.inside_quiet,
        large_download_gib: st.large_download_gib,
        download_running: st.download_running,
        pinned_revision: pinned_revision.clone(),
        unverified_namespace,
        provenance_warning: provenance_warning.clone(),
        resolved_license: Some(resolved_license.clone()),
        harness_hints: harness_hints.clone(),
        fit_mode: fitres.as_ref().map(|f| f.fits.clone()),
        fit_slot: fitres.as_ref().and_then(|f| f.slot.clone()),
    };

    if req.schedule && base.blocked.iter().all(|b| b.code == 4 || b.code == 7) {
        if unverified_namespace && !(req.allow_unverified_org && req.yes) {
            return Err(FindError::new(
                provenance_warning.unwrap_or_else(|| "unverified namespace".to_string()),
                8,
            ));
        }
        if let Err(err) = crate::licensing::ensure_model_consent(
            state_dir,
            &req.repo,
            cap,
            &resolved_license,
            req.accept_license,
            crate::licensing::ConsentMethod::CliFlag,
            false,
        ) {
            return Err(FindError::new(err.message, 8));
        }
        let plan = json!({
            "repo": req.repo, "capability": cap, "kind": kind, "name": name, "quant": quant,
            "files": files, "size_bytes": size_bytes, "ctx": ctx, "slot": req.slot,
            "pip": pip, "python": python, "run": run_cmd, "agent": req.agent,
            "revision": pinned_revision,
        });
        queue_pending(state_dir, &name, &plan, size_bytes)?;
        let mut out = base;
        out.scheduled = true;
        out.scheduled_msg = Some(format!(
            "scheduled: {name} ({} GiB) for the quiet hours {}; see \"llm-find pending\"",
            fmt_gib(size_gib),
            st.quiet_hours
        ));
        return Ok(out);
    }

    if !base.blocked.is_empty() {
        let mut out = base;
        out.code = out.blocked[0].code;
        return Ok(out);
    }
    if !req.download {
        return Ok(base);
    }
    if unverified_namespace && !(req.allow_unverified_org && req.yes) {
        return Err(FindError::new(
            provenance_warning.unwrap_or_else(|| "unverified namespace".to_string()),
            8,
        ));
    }
    if trust_cfg.require_pinned_revision && pinned_revision.is_none() {
        return Err(FindError::new(
            format!(
                "cannot pin commit revision for {} (missing commit sha); pass --revision <40-hex-sha>",
                req.repo
            ),
            9,
        ));
    }
    if let Err(msg) = crate::setup::enforce::check_download(state_dir, size_gib, req.yes) {
        return Err(FindError::new(msg, 8));
    }
    if let Err(err) = crate::licensing::ensure_model_consent(
        state_dir,
        &req.repo,
        cap,
        &resolved_license,
        req.accept_license,
        crate::licensing::ConsentMethod::CliFlag,
        req.allow_tty_prompt,
    ) {
        return Err(FindError::new(format!("{}: {}", err.code, err.message), 8));
    }

    let _lock = acquire_download_lock(state_dir)?;
    let expected: Vec<(String, u64)> = files
        .iter()
        .map(|f| {
            let sz = siblings
                .iter()
                .find(|s| s.get("rfilename").and_then(Value::as_str) == Some(f.as_str()))
                .and_then(|s| s.get("size").and_then(Value::as_u64))
                .unwrap_or(0);
            (f.clone(), sz)
        })
        .collect();
    let expected_sha256 = extract_expected_sha256(siblings, &files);

    let mut out = base;
    out.downloaded = true;
    if kind == "gguf" {
        let q_str = quant.as_deref().unwrap_or("Q4_K_M");
        let rc = run_download_cmd(
            &hf_cmd_argv_rev(&req.repo, &files, pinned_revision.as_deref()),
            &[("HF_XET_NUM_CONCURRENT_RANGE_GETS", "4")],
            None,
        );
        if rc != 0 {
            return Err(FindError::new("hf download failed; nothing registered", 3));
        }
        let verified_digests = verify_files_and_hygiene(
            &repo_slug(&req.repo),
            &expected,
            &expected_sha256,
            trust_cfg.inspect_gguf_templates,
        )?;
        crate::finder::media_lora::write_verified_license_sidecars(
            &name,
            &req.repo,
            pinned_revision.as_deref(),
            &verified_digests,
            &resolved_license,
        )?;
        register_gguf(
            &mut cfg,
            &RegisterGgufArgs {
                state_dir,
                name: &name,
                repo: &req.repo,
                quant: q_str,
                size_bytes,
                cap,
                date: &date,
                ctx,
                est: est.as_ref(),
                slot: req.slot.as_deref(),
                params_b: params.total_b,
                pinned_revision: pinned_revision.as_deref(),
                sha256_digests: &verified_digests,
                hf_detail: Some(&detail),
                license_id: Some(resolved_license.license_id.as_str()),
                runtime: requested_rt,
                adapter_of: req.adapter_of.as_deref(),
                lora_scale: req.lora_scale,
            },
        )?;
        out.registered = true;
        out.registered_msg = Some(format!(
            "registered:  {name} (model id for llm-ask, llm-use, and the gateway)"
        ));
        log_download(&LogDownloadArgs {
            state_dir,
            name: &name,
            repo: &req.repo,
            cap,
            kind,
            size_bytes,
            quant: Some(q_str),
            agent: req.agent.as_deref(),
        });
        let _ = crate::profiles::sync::sync_if_due(state_dir, false, false);
        let (matched, hint) =
            crate::profiles::contribute::post_download_profile_status(state_dir, &name, &req.repo);
        out.profile_matched = matched;
        out.profile_contribute_hint = hint;
    } else {
        let steps = tool_steps(&name, &python, pip.as_deref(), &req.repo, &files, state_dir);
        run_tool_steps(&steps)?;
        verify_files_and_hygiene(
            &repo_slug(&req.repo),
            &expected,
            &expected_sha256,
            trust_cfg.inspect_gguf_templates,
        )?;
        let run_final =
            run_cmd.unwrap_or_else(|| format!("see https://huggingface.co/{}", req.repo));
        register_tool(
            &mut cfg,
            &RegisterToolArgs {
                state_dir,
                name: &name,
                repo: &req.repo,
                size_bytes,
                cap,
                run: &run_final,
                date: &date,
            },
        )?;
        out.registered = true;
        out.registered_msg = Some(format!("registered:  {name} (tool)"));
        out.run_cmd = Some(run_final);
        log_download(&LogDownloadArgs {
            state_dir,
            name: &name,
            repo: &req.repo,
            cap,
            kind,
            size_bytes,
            quant: None,
            agent: req.agent.as_deref(),
        });
    }
    out.harness_msg = sync_harness_msg(state_dir);
    out.notify_msg = notify_gateway_msg(state_dir).await;
    Ok(out)
}

/// Structured entry point for MCP `locaility_find_get`.
pub async fn execute_get_json(
    req: GetRequest,
    state_dir: &Path,
) -> Result<(i32, Value), FindError> {
    let out = execute_get(&req, state_dir).await?;
    Ok((out.code, out.to_json()))
}

#[cfg(test)]
#[path = "get_tests.rs"]
mod tests;
