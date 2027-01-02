// crates/locaility-domain/src/finder/tool_repair.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-weight-redownload Python tool virtualenv repair (`llm-find repair-tools`),
//! migrating existing `config.json["tools"]` venvs onto hardware-matched PyTorch
//! wheel indexes (AMD ROCm, NVIDIA CUDA, Apple MPS, or CPU) while preserving
//! cached Hugging Face weight snapshots.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_kit::take_opt_val;
use crate::finder::actions::{acquire_download_lock, load_state_config, save_config_with_backup};
use crate::finder::hf::load_catalog;
use crate::finder::tool_recipe::{
    classify_pytorch_backend, pip_spec_uses_pytorch, run_tool_steps, tool_steps_for_hw_at_venv,
    tool_venv_dir, venv_python_path, ToolStep,
};
use crate::finder::FindError;
use crate::hardware::HardwareInfo;
use crate::runtime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairToolRow {
    pub name: String,
    pub capability: String,
    pub model_repo: String,
    pub venv: String,
    pub current_backend: String,
    pub target_backend: String,
    pub needs_repair: bool,
    pub snapshot_cached: bool,
    pub commands: Vec<String>,
    pub repaired: bool,
}

struct PlannedToolRepair {
    row: RepairToolRow,
    pip: Option<String>,
    steps: Vec<ToolStep>,
}

/// True when `<HF_HUB_CACHE>/models--<org>--<repo>/snapshots/<rev>` exists and is non-empty.
pub fn hf_repo_snapshot_cached(repo: &str) -> bool {
    let trimmed = repo.trim();
    if trimmed.is_empty() || !trimmed.contains('/') {
        return false;
    }
    let snaps_dir = runtime::hf_hub_dir()
        .join(format!("models--{}", trimmed.replace('/', "--")))
        .join("snapshots");
    let Ok(entries) = std::fs::read_dir(&snaps_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.is_dir()
            && std::fs::read_dir(&path)
                .ok()
                .is_some_and(|mut sub| sub.next().is_some())
    })
}

/// Inspect the installed PyTorch compute backend inside `venv_dir`. Always flags
/// missing virtualenvs (`"missing_venv"`) and broken `import torch` environments
/// (`"broken_torch"`) even if `entry["pytorch_backend"]` was previously stamped.
pub fn probe_installed_pytorch_backend(venv_dir: &Path, _entry: &Value) -> String {
    let vpy = venv_python_path(venv_dir);
    if !venv_dir.is_dir() || !vpy.is_file() {
        return "missing_venv".to_string();
    }
    let script = "import torch; print('rocm' if getattr(torch.version, 'hip', None) else ('cuda' if getattr(torch.version, 'cuda', None) else ('mps' if hasattr(torch.backends, 'mps') and torch.backends.mps.is_built() else 'cpu')))";
    if let Ok(out) = Command::new(&vpy)
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout)
                .trim()
                .to_ascii_lowercase();
            if matches!(s.as_str(), "rocm" | "cuda" | "mps" | "cpu") {
                return s;
            }
        }
    }
    "broken_torch".to_string()
}

fn plan_repairs_internal(
    state_dir: &Path,
    filter_tool: Option<&str>,
    force: bool,
    hw: &HardwareInfo,
) -> Result<Vec<PlannedToolRepair>, FindError> {
    let cfg = load_state_config(state_dir);
    let (_, recipes) = load_catalog(state_dir)?;
    let target_backend = classify_pytorch_backend(hw).to_string();

    let Some(tools_map) = cfg.get("tools").and_then(Value::as_object) else {
        if let Some(want) = filter_tool {
            return Err(FindError::new(
                format!("tool '{want}' is not registered in config tools"),
                2,
            ));
        }
        return Ok(Vec::new());
    };
    if let Some(want) = filter_tool {
        if !tools_map.contains_key(want) {
            return Err(FindError::new(
                format!("tool '{want}' is not registered in config tools"),
                2,
            ));
        }
    }

    let mut names: Vec<&String> = tools_map.keys().collect();
    names.sort();
    let mut out = Vec::new();

    for name in names {
        if let Some(want) = filter_tool {
            if name != want {
                continue;
            }
        }
        let entry = &tools_map[name];
        let capability = entry
            .get("capabilities")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let recipe = recipes.get(&capability).cloned().unwrap_or_default();
        let pip = entry
            .get("pip")
            .and_then(Value::as_str)
            .or_else(|| recipe.get("pip").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let default_py = if runtime::which("uv").is_some() {
            recipe
                .get("python")
                .and_then(Value::as_str)
                .unwrap_or("3.11")
        } else {
            "python3"
        };
        let python = entry
            .get("python")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_py);

        let venv_path = entry
            .get("venv")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| tool_venv_dir(state_dir, name));
        let model_repo = entry
            .get("model_repo")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let uses_torch = pip.as_deref().is_some_and(pip_spec_uses_pytorch)
            || entry.get("pytorch_backend").is_some();
        let current_backend = if uses_torch {
            probe_installed_pytorch_backend(&venv_path, entry)
        } else if venv_python_path(&venv_path).is_file() {
            "none".to_string()
        } else {
            "missing_venv".to_string()
        };

        let snapshot_cached = model_repo.is_empty() || hf_repo_snapshot_cached(&model_repo);
        let needs_repair = force
            || current_backend == "missing_venv"
            || (uses_torch && current_backend != target_backend);

        let steps = tool_steps_for_hw_at_venv(
            &venv_path,
            python,
            pip.as_deref(),
            &model_repo,
            &[],
            true,
            snapshot_cached,
            hw,
        );
        let commands = steps.iter().map(|s| s.display.clone()).collect();
        out.push(PlannedToolRepair {
            row: RepairToolRow {
                name: name.clone(),
                capability,
                model_repo,
                venv: venv_path.display().to_string(),
                current_backend,
                target_backend: if uses_torch {
                    target_backend.clone()
                } else {
                    "none".to_string()
                },
                needs_repair,
                snapshot_cached,
                commands,
                repaired: false,
            },
            pip,
            steps,
        });
    }
    Ok(out)
}

pub fn plan_tool_repairs(
    state_dir: &Path,
    filter_tool: Option<&str>,
    hw: &HardwareInfo,
) -> Result<Vec<RepairToolRow>, FindError> {
    Ok(plan_repairs_internal(state_dir, filter_tool, false, hw)?
        .into_iter()
        .map(|p| p.row)
        .collect())
}

pub fn cmd_repair_tools(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut filter_tool: Option<String> = None;
    let mut force = false;
    let mut dry_run = false;
    let mut yes = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--tool" => {
                filter_tool =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?);
            }
            "--force" => force = true,
            "--dry-run" => dry_run = true,
            "--yes" => yes = true,
            "--json" => as_json = true,
            _ if k.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {k}"), 2));
            }
            _ if filter_tool.is_none() => filter_tool = Some(argv[i].clone()),
            _ => return Err(FindError::new(format!("unexpected arg {}", argv[i]), 2)),
        }
        i += 1;
    }

    let hw = crate::hardware::detect_info().unwrap_or_default();
    let target_backend = classify_pytorch_backend(&hw);
    let mut planned = plan_repairs_internal(state_dir, filter_tool.as_deref(), force, &hw)?;
    let execute = yes && !dry_run;

    if execute && planned.iter().any(|p| p.row.needs_repair) {
        let _lock = acquire_download_lock(state_dir)?;
        let mut cfg = load_state_config(state_dir);
        for item in &mut planned {
            if !item.row.needs_repair {
                continue;
            }
            run_tool_steps(&item.steps)?;
            if item.row.target_backend != "none" {
                let verified =
                    probe_installed_pytorch_backend(Path::new(&item.row.venv), &Value::Null);
                if verified != item.row.target_backend {
                    return Err(FindError::new(
                        format!(
                            "tool '{}' venv rebuilt at {}, but verified PyTorch backend is '{}' instead of expected '{}'",
                            item.row.name, item.row.venv, verified, item.row.target_backend
                        ),
                        3,
                    ));
                }
            }
            if let Some(tool_obj) = cfg
                .get_mut("tools")
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut(&item.row.name))
                .and_then(Value::as_object_mut)
            {
                if item.row.target_backend != "none" {
                    tool_obj.insert(
                        "pytorch_backend".to_string(),
                        json!(item.row.target_backend),
                    );
                }
                if let Some(ref p) = item.pip {
                    tool_obj
                        .entry("pip".to_string())
                        .or_insert_with(|| json!(p));
                }
            }
            item.row.repaired = true;
            item.row.current_backend = item.row.target_backend.clone();
            item.row.needs_repair = false;
        }
        save_config_with_backup(state_dir, &cfg)?;
    }

    let rows: Vec<RepairToolRow> = planned.into_iter().map(|p| p.row).collect();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "host_pytorch_backend": target_backend,
                "dry_run": !execute,
                "tools": rows,
            }))
            .unwrap_or_default()
        );
        return Ok(0);
    }

    if rows.is_empty() {
        println!("no tools registered in config.json");
        return Ok(0);
    }
    for r in &rows {
        let status = if r.repaired {
            "repaired"
        } else if r.needs_repair {
            "needs_repair"
        } else {
            "ok"
        };
        println!(
            "{:<24} {:<18} backend={}->{} cached_weights={} [{}]",
            r.name, r.capability, r.current_backend, r.target_backend, r.snapshot_cached, status
        );
        if r.needs_repair && !execute {
            for cmd in &r.commands {
                println!("  + {cmd}");
            }
        }
    }
    if !execute && rows.iter().any(|r| r.needs_repair) {
        println!(
            "\ndry run: nothing modified. Re-run with --yes to rebuild tool venv(s) without re-downloading cached weights."
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{GpuInfo, HardwareInfo};
    use serde_json::json;

    fn amd_linux_hw() -> HardwareInfo {
        HardwareInfo {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            gpus: vec![GpuInfo {
                vendor: "amd".to_string(),
                index: 0,
                name: "AMD Radeon RX 7900 XTX".to_string(),
                vram_total_mib: 24576,
                vram_free_mib: 22000,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..HardwareInfo::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn plan_tool_repairs_flags_cuda_venv_on_amd_host_and_skips_hf_download_when_cached() {
        let _lock = crate::kit::test_env::lock_env();
        let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-repair");
        let fake_hf = dir.join("hf_hub");
        let snap = fake_hf
            .join("models--microsoft--TRELLIS-image-large")
            .join("snapshots")
            .join("25e0d31ffbebe4b5a97464dd851910efc3002d96");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(snap.join("pipeline.json"), b"{}").unwrap();

        let venv_dir = dir.join("tools").join("trellis-image-large");
        std::fs::create_dir_all(venv_dir.join("bin")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fake_py = venv_dir.join("bin/python");
            std::fs::write(&fake_py, "#!/bin/sh\necho cuda\n").unwrap();
            std::fs::set_permissions(&fake_py, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let cfg = json!({
            "schema_version": 1,
            "tools": {
                "trellis-image-large": {
                    "capabilities": ["3d"],
                    "runtime": "python-venv",
                    "venv": venv_dir.display().to_string(),
                    "model_repo": "microsoft/TRELLIS-image-large",
                    "size_gib": 3.07,
                    "pytorch_backend": "cuda",
                    "run": "{venv}/bin/python {model_dir}/run.py --pretrained-model {model_dir} --output-dir {output} {input}"
                }
            }
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        let _hf_guard = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &fake_hf);
        let rows = plan_tool_repairs(&dir, None, &amd_linux_hw()).unwrap();

        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.name, "trellis-image-large");
        assert_eq!(r.current_backend, "cuda");
        assert_eq!(r.target_backend, "rocm");
        assert!(
            r.needs_repair,
            "CUDA venv on AMD host must flag needs_repair"
        );
        assert!(r.snapshot_cached, "cached HF snapshot must be detected");
        assert!(
            r.commands.iter().any(|c| c.contains("--clear")),
            "repair plan must rebuild venv with --clear: {:?}",
            r.commands
        );
        assert!(
            r.commands.iter().any(|c| c.contains("rocm")),
            "repair plan must pass ROCm index URL: {:?}",
            r.commands
        );
        assert!(
            !r.commands.iter().any(|c| c.contains("hf download")),
            "repair plan must NOT re-download cached HF weights: {:?}",
            r.commands
        );

        let rc = cmd_repair_tools(&["--dry-run".to_string()], &dir).unwrap();
        assert_eq!(rc, 0);
        let missing_err =
            cmd_repair_tools(&["--tool".to_string(), "nonexistent".to_string()], &dir).unwrap_err();
        assert_eq!(missing_err.code, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn repair_tools_flags_missing_venv_and_broken_torch_even_when_config_stamps_matching_backend() {
        use std::os::unix::fs::PermissionsExt;

        let _lock = crate::kit::test_env::lock_env();
        let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-repair-stale");
        let missing_venv = dir.join("tools").join("deleted-venv");
        let broken_venv = dir.join("tools").join("broken-torch");
        std::fs::create_dir_all(broken_venv.join("bin")).unwrap();
        let broken_py = broken_venv.join("bin/python");
        std::fs::write(
            &broken_py,
            "#!/bin/sh\necho 'ImportError: libamdhip64.so' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&broken_py, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = json!({
            "schema_version": 1,
            "tools": {
                "deleted-tool": {
                    "capabilities": ["3d"],
                    "venv": missing_venv.display().to_string(),
                    "pytorch_backend": "rocm"
                },
                "broken-tool": {
                    "capabilities": ["video-generation"],
                    "venv": broken_venv.display().to_string(),
                    "pytorch_backend": "rocm"
                }
            }
        });
        std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();

        let rows = plan_tool_repairs(&dir, None, &amd_linux_hw()).unwrap();
        assert_eq!(rows.len(), 2);
        let del_row = rows.iter().find(|r| r.name == "deleted-tool").unwrap();
        assert_eq!(del_row.current_backend, "missing_venv");
        assert!(
            del_row.needs_repair,
            "deleted venv must require repair even if pytorch_backend=rocm"
        );

        let brk_row = rows.iter().find(|r| r.name == "broken-tool").unwrap();
        assert_eq!(brk_row.current_backend, "broken_torch");
        assert!(
            brk_row.needs_repair,
            "broken import torch must require repair even if pytorch_backend=rocm"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_venv_plan_repairs_cross_platform() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-repair-xplat");
        let missing_venv = dir.join("tools").join("trellis-image-large");
        std::fs::write(
            dir.join("config.json"),
            json!({
                "schema_version": 1,
                "tools": {
                    "trellis-image-large": {
                        "capabilities": ["3d"],
                        "venv": missing_venv.display().to_string(),
                        "pytorch_backend": "rocm"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let rows = plan_tool_repairs(&dir, None, &amd_linux_hw()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].current_backend, "missing_venv");
        assert!(rows[0].needs_repair);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn cmd_repair_tools_fails_closed_when_rebuilt_venv_still_mismatches_target_backend() {
        use std::os::unix::fs::PermissionsExt;

        let _lock = crate::kit::test_env::lock_env();
        let dir = crate::kit::test_env::unique_temp_dir("locaility-tool-repair-verify-fail");
        let fake_hf = dir.join("hf_hub");
        let snap = fake_hf
            .join("models--microsoft--TRELLIS-image-large")
            .join("snapshots")
            .join("rev1");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(snap.join("pipeline.json"), b"{}").unwrap();

        let hw_file = dir.join("hw.json");
        std::fs::write(&hw_file, serde_json::to_string(&amd_linux_hw()).unwrap()).unwrap();

        let venv_dir = dir.join("tools").join("trellis-image-large");
        std::fs::create_dir_all(venv_dir.join("bin")).unwrap();
        let fake_py = venv_dir.join("bin/python");
        std::fs::write(&fake_py, "#!/bin/sh\necho cuda\n").unwrap();
        std::fs::set_permissions(&fake_py, std::fs::Permissions::from_mode(0o755)).unwrap();

        let uv_bin_dir = dir.join("mock-bin");
        std::fs::create_dir_all(&uv_bin_dir).unwrap();
        let fake_uv = uv_bin_dir.join("uv");
        // Simulates a buggy index install that exits 0 while installing a CUDA wheel into the venv.
        std::fs::write(
            &fake_uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"venv\" ]; then\n  mkdir -p \"{}/bin\"\n  printf '#!/bin/sh\\necho cuda\\n' > \"{}/bin/python\"\n  chmod +x \"{}/bin/python\"\nfi\nexit 0\n",
                venv_dir.display(),
                venv_dir.display(),
                venv_dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_uv, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = json!({
            "schema_version": 1,
            "tools": {
                "trellis-image-large": {
                    "capabilities": ["3d"],
                    "runtime": "python-venv",
                    "venv": venv_dir.display().to_string(),
                    "model_repo": "microsoft/TRELLIS-image-large",
                    "pytorch_backend": "cuda"
                }
            }
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        let orig_path = std::env::var_os("PATH").unwrap_or_default();
        let merged_path = std::env::join_paths(
            std::iter::once(uv_bin_dir).chain(std::env::split_paths(&orig_path)),
        )
        .unwrap();
        let _path_g = crate::kit::test_env::EnvGuard::set("PATH", merged_path.to_str().unwrap());
        let _hf_g = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &fake_hf);
        let _hw_g = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw_file);

        let err = cmd_repair_tools(&["--yes".to_string()], &dir)
            .expect_err("repair-tools must fail closed when post-install PyTorch backend still mismatches target");
        assert_eq!(err.code, 3);
        assert!(
            err.msg.contains("cuda") && err.msg.contains("rocm"),
            "expected mismatch details in error, got: {}",
            err.msg
        );
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            saved["tools"]["trellis-image-large"]["pytorch_backend"], "cuda",
            "failed repair must not overwrite pytorch_backend with false rocm stamp"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
