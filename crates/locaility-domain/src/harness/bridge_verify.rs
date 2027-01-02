// crates/locaility-domain/src/harness/bridge_verify.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Closed-loop headless companion bridge + local VLM `render_critic` verifier
//! (`author -> headless CLI compile/render/DRC -> VLM render_critic -> repair`)
//! for `locaility harness run` and `locaility harness test-drive`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::Config;
use crate::facets::extract::{extract_prompt_facets, RequestFacetAnalysis};
use crate::facets::{effective_model_modalities, Modality};

use super::bridges::{load_bridges, BridgeEntry};
use super::bridges_detect::{detect_host_binary_in_dirs, platform_search_roots};
use super::prereqs::{augmented_user_path, current_home_dir};
use super::runner::{build_argv_and_env, run_command_bounded};
use super::{wire, HarnessEntry};

const BRIDGE_CLI_TIMEOUT: Duration = Duration::from_secs(120);
const REPAIR_HARNESS_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeVerifyMode {
    #[default]
    Auto,
    ForceOn,
    ForceOff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeVerifyRoundReport {
    pub round: u32,
    pub bridge_id: String,
    pub artifact_path: String,
    pub batch_argv: Vec<String>,
    pub cli_exit_code: i32,
    pub cli_diagnostics: String,
    pub preview_rendered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vlm_critic_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vlm_passed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vlm_feedback: Option<String>,
    pub passed: bool,
}

pub struct ClosedLoopVerifyOutcome {
    pub rounds: Vec<BridgeVerifyRoundReport>,
    pub final_passed: bool,
    pub bridge_id: Option<String>,
    pub extra_stdout: String,
    pub extra_stderr: String,
}

struct ScratchVerifyDir {
    path: PathBuf,
}

impl ScratchVerifyDir {
    fn new() -> Result<Self, String> {
        Ok(Self {
            path: crate::runtime::tool_media::create_atomic_0700_scratch_dir("bridge-verify")?,
        })
    }
}

impl Drop for ScratchVerifyDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const VERIFIABLE_EXTS: &[&str] = &[
    "scad",
    "kicad_pcb",
    "blend",
    "fcstd",
    "py",
    "gd",
    "tscn",
    "godot",
];

fn scan_workspace_files(dir: &Path, depth: usize, out: &mut BTreeMap<PathBuf, Option<SystemTime>>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "__pycache__" | ".venv"
        ) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            scan_workspace_files(&path, depth + 1, out);
        } else if meta.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if VERIFIABLE_EXTS.contains(&ext.as_str()) || name == "project.godot" {
                out.insert(path, meta.modified().ok());
            }
        }
    }
}

pub fn snapshot_verifiable_files(cwd: &Path) -> BTreeMap<PathBuf, Option<SystemTime>> {
    let mut map = BTreeMap::new();
    scan_workspace_files(cwd, 0, &mut map);
    map
}

fn collect_changed_or_prompt_files(
    cwd: &Path,
    before: &BTreeMap<PathBuf, Option<SystemTime>>,
    prompt: &str,
) -> Vec<PathBuf> {
    let after = snapshot_verifiable_files(cwd);
    let mut changed: Vec<PathBuf> = after
        .iter()
        .filter(|(p, mtime)| before.get(*p) != Some(*mtime))
        .map(|(p, _)| p.clone())
        .collect();
    if changed.is_empty() {
        let p_low = prompt.to_ascii_lowercase();
        for path in after.keys() {
            if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                if p_low.contains(&fname.to_ascii_lowercase()) {
                    changed.push(path.clone());
                }
            }
        }
    }
    changed.sort();
    changed
}

fn headless_binaries_for_bridge(b: &BridgeEntry) -> Vec<String> {
    b.host_binaries
        .iter()
        .filter(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "openscad"
                    | "openscad.exe"
                    | "kicad-cli"
                    | "kicad-cli.exe"
                    | "blender"
                    | "blender.exe"
                    | "freecadcmd"
                    | "freecadcmd.exe"
                    | "godot"
                    | "godot4"
                    | "godot.exe"
                    | "godot4.exe"
            )
        })
        .cloned()
        .collect()
}

fn resolve_candidate_bridges(
    state_dir: &Path,
    fa: &RequestFacetAnalysis,
    prompt: &str,
) -> Vec<(BridgeEntry, PathBuf)> {
    let Ok(bridges) = load_bridges(state_dir) else {
        return Vec::new();
    };
    let p_low = prompt.to_ascii_lowercase();
    let mut cands = Vec::new();
    for b in bridges {
        let hinted = fa.bridge_hints.iter().any(|h| h == &b.id)
            || (b.id == "openscad-cli" && (p_low.contains("openscad") || p_low.contains(".scad")))
            || (b.id == "kicad-mcp" && (p_low.contains("kicad") || p_low.contains(".kicad_pcb")))
            || (b.id == "blender-mcp" && (p_low.contains("blender") || p_low.contains(".blend")))
            || (b.id == "freecad-mcp" && (p_low.contains("freecad") || p_low.contains(".fcstd")))
            || (b.id == "godot-mcp" && (p_low.contains("godot") || p_low.contains(".gd")));
        if !hinted {
            continue;
        }
        let headless_bins = headless_binaries_for_bridge(&b);
        if headless_bins.is_empty() {
            continue;
        }
        let roots = platform_search_roots(&b);
        if let Some(bin) = detect_host_binary_in_dirs(&headless_bins, &roots, true) {
            cands.push((b, bin));
        }
    }
    cands.sort_by_key(|(b, _)| {
        let explicit = p_low.contains(&b.id.replace("-cli", "").replace("-mcp", ""));
        usize::from(!explicit)
    });
    cands
}

struct PreparedBridgeBatch {
    bridge: BridgeEntry,
    artifact: PathBuf,
    argv: Vec<String>,
    preview_png: Option<PathBuf>,
    drc_json: Option<PathBuf>,
}

fn prepare_bridge_batch(
    cwd: &Path,
    files: &[PathBuf],
    candidates: &[(BridgeEntry, PathBuf)],
    scratch: &Path,
) -> Option<PreparedBridgeBatch> {
    for file in files {
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let file_s = file.to_string_lossy().to_string();
        for (bridge, bin) in candidates {
            let bin_s = bin.to_string_lossy().to_string();
            match (bridge.id.as_str(), ext.as_str()) {
                ("openscad-cli", "scad") => {
                    let png = scratch.join("preview.png");
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv: vec![
                            bin_s,
                            "-o".into(),
                            png.to_string_lossy().to_string(),
                            "--imgsize=1024,1024".into(),
                            file_s,
                        ],
                        preview_png: Some(png),
                        drc_json: None,
                    });
                }
                ("kicad-mcp", "kicad_pcb") => {
                    let drc = scratch.join("drc.json");
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv: vec![
                            bin_s,
                            "pcb".into(),
                            "drc".into(),
                            "--format".into(),
                            "json".into(),
                            "--output".into(),
                            drc.to_string_lossy().to_string(),
                            file_s,
                        ],
                        preview_png: None,
                        drc_json: Some(drc),
                    });
                }
                ("blender-mcp", "blend") => {
                    let png = scratch.join("preview_1.png");
                    let pat = scratch.join("preview_#").to_string_lossy().to_string();
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv: vec![
                            bin_s,
                            "--background".into(),
                            file_s,
                            "--render-output".into(),
                            pat,
                            "--render-format".into(),
                            "PNG".into(),
                            "--render-frame".into(),
                            "1".into(),
                        ],
                        preview_png: Some(png),
                        drc_json: None,
                    });
                }
                ("blender-mcp", "py") => {
                    let txt = fs::read_to_string(file).unwrap_or_default();
                    if txt.contains("bpy") || candidates.len() == 1 {
                        return Some(PreparedBridgeBatch {
                            bridge: bridge.clone(),
                            artifact: file.clone(),
                            argv: vec![
                                bin_s,
                                "--background".into(),
                                "--python-exit-code".into(),
                                "1".into(),
                                "--python".into(),
                                file_s,
                            ],
                            preview_png: None,
                            drc_json: None,
                        });
                    }
                }
                ("freecad-mcp", "py") => {
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv: vec![bin_s, file_s],
                        preview_png: None,
                        drc_json: None,
                    });
                }
                ("freecad-mcp", "fcstd") => {
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv: vec![
                            bin_s,
                            "-c".into(),
                            "import sys, FreeCAD; doc = FreeCAD.openDocument(sys.argv[-1]); assert doc is not None".into(),
                            file_s,
                        ],
                        preview_png: None,
                        drc_json: None,
                    });
                }
                ("godot-mcp", "gd" | "tscn" | "godot") => {
                    let mut proj_dir = cwd.to_path_buf();
                    let mut anc = file.parent();
                    while let Some(dir) = anc {
                        if dir.join("project.godot").is_file() {
                            proj_dir = dir.to_path_buf();
                            break;
                        }
                        if dir == cwd {
                            break;
                        }
                        anc = dir.parent();
                    }
                    let mut argv = vec![
                        bin_s,
                        "--headless".into(),
                        "--path".into(),
                        proj_dir.to_string_lossy().to_string(),
                        "--check-only".into(),
                    ];
                    if ext == "gd" {
                        let script_arg = file
                            .strip_prefix(&proj_dir)
                            .unwrap_or(file)
                            .to_string_lossy()
                            .to_string();
                        argv.push("--script".into());
                        argv.push(script_arg);
                    }
                    argv.push("--quit".into());
                    return Some(PreparedBridgeBatch {
                        bridge: bridge.clone(),
                        artifact: file.clone(),
                        argv,
                        preview_png: None,
                        drc_json: None,
                    });
                }
                _ => {}
            }
        }
    }
    None
}

fn parse_kicad_drc_violations(drc_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(drc_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let mut issues = Vec::new();
    for key in ["violations", "unconnected_items"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            for item in arr.iter().take(5) {
                let desc = item
                    .get("description")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("type").and_then(Value::as_str))
                    .unwrap_or("DRC violation");
                issues.push(desc.to_string());
            }
        }
    }
    (!issues.is_empty()).then(|| format!("KiCad DRC violations: {}", issues.join("; ")))
}

fn is_usable_vlm(cfg: &Config, name: &str, spec: &crate::config::ModelSpec) -> bool {
    if !effective_model_modalities(name, spec).contains(&Modality::ImageIn) {
        return false;
    }
    let installed =
        cfg.runtime == "static" || spec.url.is_some() || crate::runtime::is_downloaded(spec);
    if !installed {
        return false;
    }
    cfg.slots.is_empty()
        || spec.url.is_some()
        || cfg
            .slots
            .iter()
            .any(|s| s.memory_gib <= 0.0 || spec.memory_gib <= s.memory_gib)
}

fn find_vlm_critic_model(cfg: &Config, author_model: &str) -> Option<String> {
    if let Some(spec) = cfg.models.get(author_model) {
        if is_usable_vlm(cfg, author_model, spec) {
            return Some(author_model.to_string());
        }
    }
    cfg.models
        .iter()
        .find(|(name, spec)| is_usable_vlm(cfg, name, spec))
        .map(|(name, _)| name.clone())
}

fn extract_json_object_slice(raw: &str) -> Option<&str> {
    let trimmed = if let Some(idx) = raw.rfind("</think>") {
        &raw[idx + 8..]
    } else {
        raw
    };
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end >= start).then_some(&trimmed[start..=end])
}

fn query_local_vlm_render_critic(
    raw_cfg: &Value,
    parsed_cfg: &Config,
    vlm_model: &str,
    prompt: &str,
    png_path: &Path,
    task_id: Option<&str>,
) -> Option<(bool, String)> {
    let png_bytes = fs::read(png_path).ok().filter(|b| !b.is_empty())?;
    let b64 = crate::licensing::sidecar::b64_encode(&png_bytes);
    let url = format!(
        "{}/chat/completions",
        wire::gateway_base_url(raw_cfg).trim_end_matches('/')
    );
    let payload = json!({
        "model": vlm_model,
        "temperature": 0.0,
        "max_tokens": 256,
        "messages": [
            {
                "role": "system",
                "content": "You are a strict geometric and visual QA critic. Inspect the rendered preview against the user's specification and respond ONLY with JSON: {\"passed\": true|false, \"defects\": [\"concise actionable defect\"]}"
            },
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": format!("Task specification: {prompt}")},
                    {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}}
                ]
            }
        ]
    });
    let url_owned = url;
    let timeout_s = parsed_cfg.gateway.queue_timeout_s.max(180.0);
    let mut hdrs: Vec<(&'static str, String)> = crate::cli_use::admin_headers(parsed_cfg);
    hdrs.push(("X-LOCAILITY-Facet", "vision/render-critique/qa".to_string()));
    hdrs.push(("X-LOCAILITY-Agent", "locaility-render-critic".to_string()));
    if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
        hdrs.push(("X-LOCAILITY-Task", tid.to_string()));
        hdrs.push(("X-LOCAILITY-Task-Pid", std::process::id().to_string()));
    }
    let resp = std::thread::scope(|s| {
        s.spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(crate::http_client::post_json(
                &url_owned, &hdrs, &payload, timeout_s,
            ))
            .ok()
        })
        .join()
        .ok()
        .flatten()
    })?;
    let (status, body) = resp;
    if !(200..300).contains(&status) {
        return None;
    }
    let content = body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)?;
    let slice = extract_json_object_slice(content)?;
    let parsed: Value = serde_json::from_str(slice).ok()?;
    let passed = parsed.get("passed").and_then(Value::as_bool)?;
    let defects: Vec<String> = parsed
        .get("defects")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some((passed, defects.join("; ")))
}

#[allow(clippy::too_many_arguments)]
pub fn run_closed_loop_if_applicable(
    state_dir: &Path,
    raw_cfg: &Value,
    parsed_cfg: &Config,
    entry: &HarnessEntry,
    model: &str,
    prompt: &str,
    cwd: &Path,
    before_files: &BTreeMap<PathBuf, Option<SystemTime>>,
    is_auto: bool,
    read_only: bool,
    mode: BridgeVerifyMode,
    max_rounds: u32,
    task_id: Option<&str>,
) -> ClosedLoopVerifyOutcome {
    let noop = ClosedLoopVerifyOutcome {
        rounds: Vec::new(),
        final_passed: true,
        bridge_id: None,
        extra_stdout: String::new(),
        extra_stderr: String::new(),
    };
    if read_only || mode == BridgeVerifyMode::ForceOff {
        return noop;
    }
    if mode == BridgeVerifyMode::Auto && !is_auto {
        return noop;
    }

    let fa = extract_prompt_facets(prompt, None, None);
    let candidates = resolve_candidate_bridges(state_dir, &fa, prompt);
    if candidates.is_empty() {
        return noop;
    }

    let max_r = max_rounds.clamp(1, 5);
    let vlm_model = find_vlm_critic_model(parsed_cfg, model);
    let aug_path = augmented_user_path(current_home_dir().as_deref());
    let mut rounds = Vec::new();
    let mut extra_stdout = String::new();
    let mut extra_stderr = String::new();
    let mut active_bridge_id: Option<String> = None;

    for round in 1..=max_r {
        let changed = collect_changed_or_prompt_files(cwd, before_files, prompt);
        let Ok(scratch) = ScratchVerifyDir::new() else {
            break;
        };
        let Some(prep) = prepare_bridge_batch(cwd, &changed, &candidates, &scratch.path) else {
            break;
        };
        active_bridge_id = Some(prep.bridge.id.clone());

        let (prog, rest) = prep.argv.split_first().expect("non-empty bridge argv");
        let mut cli_cmd = Command::new(prog);
        cli_cmd
            .args(rest)
            .current_dir(cwd)
            .env("PATH", &aug_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let cli_out = run_command_bounded(cli_cmd, None, BRIDGE_CLI_TIMEOUT);

        let (mut cli_code, mut cli_diag) = match cli_out {
            Ok(o) => {
                let code = o.status.code().unwrap_or(1);
                let mut diag = String::from_utf8_lossy(&o.stderr).trim().to_string();
                if diag.is_empty() {
                    diag = String::from_utf8_lossy(&o.stdout).trim().to_string();
                }
                (code, diag)
            }
            Err(e) => (127, format!("failed to execute {}: {e}", prep.bridge.id)),
        };

        if cli_code == 0 {
            if let Some(ref drc) = prep.drc_json {
                if let Some(drc_err) = parse_kicad_drc_violations(drc) {
                    cli_code = 2;
                    cli_diag = drc_err;
                }
            }
        }

        let preview_rendered = prep
            .preview_png
            .as_ref()
            .is_some_and(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0));

        let mut vlm_used_model = None;
        let mut vlm_passed = None;
        let mut vlm_feedback = None;
        let mut passed = cli_code == 0;

        if passed && preview_rendered && prep.bridge.prefers_vlm_critic {
            if let (Some(ref vm), Some(ref png)) = (&vlm_model, &prep.preview_png) {
                if let Some((vp, vf)) =
                    query_local_vlm_render_critic(raw_cfg, parsed_cfg, vm, prompt, png, task_id)
                {
                    vlm_used_model = Some(vm.clone());
                    vlm_passed = Some(vp);
                    if !vf.is_empty() {
                        vlm_feedback = Some(vf);
                    }
                    passed = vp;
                }
            }
        }

        let rel_art = prep
            .artifact
            .strip_prefix(cwd)
            .unwrap_or(&prep.artifact)
            .to_string_lossy()
            .to_string();
        rounds.push(BridgeVerifyRoundReport {
            round,
            bridge_id: prep.bridge.id.clone(),
            artifact_path: rel_art.clone(),
            batch_argv: prep.argv,
            cli_exit_code: cli_code,
            cli_diagnostics: cli_diag.clone(),
            preview_rendered,
            vlm_critic_model: vlm_used_model,
            vlm_passed,
            vlm_feedback: vlm_feedback.clone(),
            passed,
        });

        if passed || round >= max_r {
            return ClosedLoopVerifyOutcome {
                rounds,
                final_passed: passed,
                bridge_id: active_bridge_id,
                extra_stdout,
                extra_stderr,
            };
        }

        let defect_summary = vlm_feedback
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cli_diag.clone());
        let repair_prompt = format!(
            "Original task: {prompt}\n\nVerification round {round} via '{}' failed on '{rel_art}':\n{defect_summary}\nFix '{rel_art}' in place so headless verification passes.",
            prep.bridge.id
        );
        let Ok((exe, args, env_map)) =
            build_argv_and_env(entry, model, &repair_prompt, false, raw_cfg, task_id)
        else {
            break;
        };
        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .current_dir(cwd)
            .env("PATH", &aug_path)
            .envs(&env_map)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if entry.stdin_prompt {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let repair_res = run_command_bounded(
            cmd,
            entry.stdin_prompt.then_some(repair_prompt.as_bytes()),
            REPAIR_HARNESS_TIMEOUT,
        );
        match repair_res {
            Ok(out) => {
                extra_stdout.push_str(&String::from_utf8_lossy(&out.stdout));
                extra_stderr.push_str(&String::from_utf8_lossy(&out.stderr));
                if !out.status.success() {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let final_passed = rounds.last().is_none_or(|r| r.passed);
    ClosedLoopVerifyOutcome {
        rounds,
        final_passed,
        bridge_id: active_bridge_id,
        extra_stdout,
        extra_stderr,
    }
}

#[cfg(all(test, unix))]
#[path = "bridge_verify_tests.rs"]
mod tests;
