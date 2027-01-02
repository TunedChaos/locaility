// crates/locaility-domain/src/finder/tool_recipe.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native tool-recipe support for `llm-find get`: the venv, pip, and weight-download
//! steps for kind=tool capabilities, plus registration in the config "tools" map.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::finder::actions::{
    hf_cmd_argv, hf_cmd_display, run_download_cmd, save_config_with_backup,
};
use crate::finder::{FindError, GIB};
use crate::hardware::HardwareInfo;
use crate::runtime;

pub const PYTORCH_ROCM_INDEX_URL: &str = "https://download.pytorch.org/whl/rocm7.2";
pub const PYTORCH_CPU_INDEX_URL: &str = "https://download.pytorch.org/whl/cpu";
pub const PYPI_SIMPLE_URL: &str = "https://pypi.org/simple";

/// Classify the PyTorch compute backend (`"rocm"`, `"cuda"`, `"mps"`, or `"cpu"`)
/// matching `hw`.
pub fn classify_pytorch_backend(hw: &HardwareInfo) -> &'static str {
    let os = hw.os.trim().to_ascii_lowercase();
    if os == "macos" || os == "darwin" {
        return "mps";
    }
    let has_nvidia = hw
        .gpus
        .iter()
        .any(|g| g.vendor.eq_ignore_ascii_case("nvidia"));
    let has_amd = hw.gpus.iter().any(|g| g.vendor.eq_ignore_ascii_case("amd"));
    if has_nvidia {
        return "cuda";
    }
    if os == "linux" && has_amd {
        return "rocm";
    }
    "cpu"
}

/// Select an alternate PyTorch wheel `--index-url` when host hardware requires
/// ROCm (Linux AMD) or lightweight CPU-only wheels (zero discrete GPUs on Linux/Windows).
/// NVIDIA and macOS arm64 use default PyPI wheels (`None`), overridable via
/// `LOCAILITY_PYTORCH_INDEX_URL`.
pub fn select_pytorch_index_url(hw: &HardwareInfo) -> Option<String> {
    if let Some(custom) = std::env::var("LOCAILITY_PYTORCH_INDEX_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(custom);
    }
    match classify_pytorch_backend(hw) {
        "rocm" => Some(PYTORCH_ROCM_INDEX_URL.to_string()),
        "cpu" => Some(PYTORCH_CPU_INDEX_URL.to_string()),
        _ => None,
    }
}

/// True when a whitespace-separated `pip` requirement list references `torch`,
/// `torchvision`, or `torchaudio`.
pub fn pip_spec_uses_pytorch(pip: &str) -> bool {
    pip.split_whitespace().any(|tok| {
        let base = tok
            .split(['=', '<', '>', '!', '[', '@'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        matches!(base.as_str(), "torch" | "torchvision" | "torchaudio")
    })
}

/// One step of a tool recipe: argv to run, extra env vars, and the display string
/// shown to the user (with nice/ionice/env prefixes when those tools are on PATH).
#[derive(Debug, Clone)]
pub struct ToolStep {
    pub argv: Vec<String>,
    pub extra_env: Vec<(String, String)>,
    pub display: String,
}

/// The venv directory for a tool: `<state>/tools/<name>`.
pub fn tool_venv_dir(state_dir: &Path, name: &str) -> PathBuf {
    state_dir.join("tools").join(name)
}

/// The python executable inside a venv (`Scripts/python.exe` on Windows, else `bin/python`).
pub fn venv_python_path(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

/// Build tool recipe steps targeting an explicit `venv` path, hardware-matched
/// PyTorch wheel index, optional `--clear` flag, and optional HF weight skip.
#[allow(clippy::too_many_arguments)]
pub fn tool_steps_for_hw_at_venv(
    venv: &Path,
    py: &str,
    pip: Option<&str>,
    repo: &str,
    files: &[String],
    clear_existing: bool,
    skip_hf_download: bool,
    hw: &HardwareInfo,
) -> Vec<ToolStep> {
    tool_steps_for_hw_at_venv_with_uv(
        venv,
        py,
        pip,
        repo,
        files,
        clear_existing,
        skip_hf_download,
        hw,
        runtime::which("uv").is_some(),
    )
}

#[allow(clippy::too_many_arguments)]
fn tool_steps_for_hw_at_venv_with_uv(
    venv: &Path,
    py: &str,
    pip: Option<&str>,
    repo: &str,
    files: &[String],
    clear_existing: bool,
    skip_hf_download: bool,
    hw: &HardwareInfo,
    use_uv: bool,
) -> Vec<ToolStep> {
    let venv_s = venv.display().to_string();
    let py = if py.is_empty() { "python3" } else { py };
    let nice = if runtime::which("nice").is_some() {
        "nice -n 19 "
    } else {
        ""
    };
    let io = if runtime::which("ionice").is_some() {
        "ionice -c3 "
    } else {
        ""
    };
    let pip = pip.filter(|s| !s.is_empty());
    let idx_opt = pip
        .filter(|p| {
            pip_spec_uses_pytorch(p)
                && !p.contains("--index-url")
                && !p.contains("--index ")
                && !p.contains("--default-index")
        })
        .and_then(|_| select_pytorch_index_url(hw));

    let mut steps = Vec::new();
    if use_uv {
        let mut venv_argv = vec!["uv".to_string(), "venv".to_string()];
        let clear_disp = if clear_existing {
            venv_argv.push("--clear".to_string());
            "--clear "
        } else {
            ""
        };
        venv_argv.push("--python".to_string());
        venv_argv.push(py.to_string());
        venv_argv.push(venv_s.clone());
        steps.push(ToolStep {
            argv: venv_argv,
            extra_env: Vec::new(),
            display: format!("{nice}uv venv {clear_disp}--python {py} {venv_s}"),
        });
        if let Some(p) = pip {
            let vpy = venv_python_path(venv).display().to_string();
            let mut argv = vec![
                "uv".into(),
                "pip".into(),
                "install".into(),
                "--python".into(),
                vpy.clone(),
            ];
            let idx_disp = if let Some(ref idx_url) = idx_opt {
                argv.push("--index".into());
                argv.push(idx_url.clone());
                argv.push("--default-index".into());
                argv.push(PYPI_SIMPLE_URL.into());
                format!("--index {idx_url} --default-index {PYPI_SIMPLE_URL} ")
            } else {
                String::new()
            };
            argv.extend(p.split_whitespace().map(str::to_string));
            steps.push(ToolStep {
                argv,
                extra_env: vec![("UV_CONCURRENT_DOWNLOADS".into(), "1".into())],
                display: format!(
                    "env UV_CONCURRENT_DOWNLOADS=1 {nice}{io}uv pip install --python {vpy} {idx_disp}{p}"
                ),
            });
        }
    } else {
        let pybin = runtime::which(py)
            .unwrap_or_else(|| PathBuf::from("python3"))
            .display()
            .to_string();
        let mut venv_argv = vec![pybin.clone(), "-m".into(), "venv".into()];
        let clear_disp = if clear_existing {
            venv_argv.push("--clear".into());
            "--clear "
        } else {
            ""
        };
        venv_argv.push(venv_s.clone());
        steps.push(ToolStep {
            argv: venv_argv,
            extra_env: Vec::new(),
            display: format!("{nice}{pybin} -m venv {clear_disp}{venv_s}"),
        });
        if let Some(p) = pip {
            let vpy = venv_python_path(venv).display().to_string();
            let mut argv = vec![vpy.clone(), "-m".into(), "pip".into(), "install".into()];
            let idx_disp = if let Some(ref idx_url) = idx_opt {
                argv.push("--index-url".into());
                argv.push(idx_url.clone());
                argv.push("--extra-index-url".into());
                argv.push(PYPI_SIMPLE_URL.into());
                format!("--index-url {idx_url} --extra-index-url {PYPI_SIMPLE_URL} ")
            } else {
                String::new()
            };
            argv.extend(p.split_whitespace().map(str::to_string));
            steps.push(ToolStep {
                argv,
                extra_env: Vec::new(),
                display: format!("{nice}{io}{vpy} -m pip install {idx_disp}{p}"),
            });
        }
    }
    if !skip_hf_download && !repo.trim().is_empty() {
        steps.push(ToolStep {
            argv: hf_cmd_argv(repo, files),
            extra_env: vec![("HF_XET_NUM_CONCURRENT_RANGE_GETS".into(), "4".into())],
            display: hf_cmd_display(repo, files),
        });
    }
    steps
}

#[allow(clippy::too_many_arguments)]
pub fn tool_steps_for_hw(
    name: &str,
    py: &str,
    pip: Option<&str>,
    repo: &str,
    files: &[String],
    state_dir: &Path,
    clear_existing: bool,
    skip_hf_download: bool,
    hw: &HardwareInfo,
) -> Vec<ToolStep> {
    let venv = tool_venv_dir(state_dir, name);
    tool_steps_for_hw_at_venv(
        &venv,
        py,
        pip,
        repo,
        files,
        clear_existing,
        skip_hf_download,
        hw,
    )
}

/// Build the ordered steps for a tool recipe using auto-detected host hardware.
#[cfg(test)]
pub fn tool_steps(
    name: &str,
    py: &str,
    pip: Option<&str>,
    repo: &str,
    files: &[String],
    state_dir: &Path,
) -> Vec<ToolStep> {
    let hw = crate::hardware::detect_info().unwrap_or_default();
    tool_steps_for_hw(name, py, pip, repo, files, state_dir, false, false, &hw)
}

/// Run every step in order (niced, telemetry off). The first failing step aborts with
/// exit code 3; the venv and partial downloads are left for the user to inspect.
pub fn run_tool_steps(steps: &[ToolStep]) -> Result<(), FindError> {
    for step in steps {
        let env: Vec<(&str, &str)> = step
            .extra_env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let rc = run_download_cmd(&step.argv, &env, Some(&step.display));
        if rc != 0 {
            return Err(FindError::new(
                format!("tool command failed ({}); nothing registered", step.display),
                3,
            ));
        }
    }
    Ok(())
}

/// Add the tool to the config "tools" map and save. The venv directory was created by
/// `tool_steps`; the entry records how to run it afterwards.
pub struct RegisterToolArgs<'a> {
    pub state_dir: &'a Path,
    pub name: &'a str,
    pub repo: &'a str,
    pub size_bytes: u64,
    pub cap: &'a str,
    pub run: &'a str,
    pub date: &'a str,
    pub pytorch_backend: Option<&'a str>,
}

pub fn register_tool(cfg: &mut Value, args: &RegisterToolArgs<'_>) -> Result<(), FindError> {
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| FindError::new("config is not an object", 2))?;
    let tools = obj
        .entry("tools")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| FindError::new("config tools is not an object", 2))?;
    let mut entry = json!({
        "capabilities": [args.cap],
        "runtime": "python-venv",
        "venv": tool_venv_dir(args.state_dir, args.name).display().to_string(),
        "model_repo": args.repo,
        "size_gib": ((args.size_bytes as f64 / GIB) * 100.0).round() / 100.0,
        "run": args.run,
        "added_by": "llm-find",
        "added": args.date,
    });
    if let Some(pb) = args.pytorch_backend.filter(|s| !s.trim().is_empty()) {
        entry["pytorch_backend"] = json!(pb);
    }
    tools.insert(args.name.to_string(), entry);
    save_config_with_backup(args.state_dir, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn venv_dir_and_python_path() {
        let dir = Path::new("/tmp/state");
        assert_eq!(
            tool_venv_dir(dir, "whisper"),
            Path::new("/tmp/state/tools/whisper")
        );
        let py = venv_python_path(Path::new("/tmp/state/tools/whisper"));
        if cfg!(windows) {
            assert!(py.ends_with("Scripts/python.exe"));
        } else {
            assert!(py.ends_with("bin/python"));
        }
    }

    #[test]
    fn steps_shape_is_stable_regardless_of_uv() {
        let dir = Path::new("/tmp/state");
        let files = vec!["model.safetensors".to_string(), "config.json".to_string()];
        let no_pip = tool_steps("t", "python3", None, "acme/tool-7B", &files, dir);
        assert_eq!(no_pip.len(), 2);
        let with_pip = tool_steps(
            "t",
            "python3",
            Some("faster-whisper torch"),
            "acme/tool-7B",
            &files,
            dir,
        );
        assert_eq!(with_pip.len(), 3);
        assert!(with_pip[1].argv.iter().any(|a| a == "install"));
        assert!(with_pip[1].argv.iter().any(|a| a == "faster-whisper"));
        assert!(with_pip[1].argv.iter().any(|a| a == "torch"));
        let last = no_pip.last().unwrap();
        assert_eq!(last.argv, hf_cmd_argv("acme/tool-7B", &files));
        assert_eq!(
            last.extra_env,
            vec![(
                "HF_XET_NUM_CONCURRENT_RANGE_GETS".to_string(),
                "4".to_string()
            )]
        );
        assert!(last.display.contains("hf download acme/tool-7B"));
        assert!(no_pip[0].display.contains("venv"));
    }

    #[test]
    fn pytorch_index_url_and_venv_clear_follow_host_hardware() {
        use crate::hardware::{GpuInfo, HardwareInfo};

        let amd_linux = HardwareInfo {
            os: "linux".to_string(),
            gpus: vec![GpuInfo {
                vendor: "amd".to_string(),
                index: 0,
                name: "Radeon RX 7900 XTX".to_string(),
                vram_total_mib: 24576,
                vram_free_mib: 20000,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..HardwareInfo::default()
        };
        assert_eq!(classify_pytorch_backend(&amd_linux), "rocm");
        assert_eq!(
            select_pytorch_index_url(&amd_linux).as_deref(),
            Some(PYTORCH_ROCM_INDEX_URL)
        );

        let nvidia_linux = HardwareInfo {
            os: "linux".to_string(),
            gpus: vec![GpuInfo {
                vendor: "nvidia".to_string(),
                index: 0,
                name: "RTX 4090".to_string(),
                vram_total_mib: 24576,
                vram_free_mib: 20000,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..HardwareInfo::default()
        };
        assert_eq!(classify_pytorch_backend(&nvidia_linux), "cuda");
        assert_eq!(select_pytorch_index_url(&nvidia_linux), None);

        let cpu_linux = HardwareInfo {
            os: "linux".to_string(),
            gpus: Vec::new(),
            gpu_count: 0,
            ..HardwareInfo::default()
        };
        assert_eq!(classify_pytorch_backend(&cpu_linux), "cpu");
        assert_eq!(
            select_pytorch_index_url(&cpu_linux).as_deref(),
            Some(PYTORCH_CPU_INDEX_URL)
        );

        let mac_mps = HardwareInfo {
            os: "macos".to_string(),
            gpus: Vec::new(),
            gpu_count: 0,
            ..HardwareInfo::default()
        };
        assert_eq!(classify_pytorch_backend(&mac_mps), "mps");
        assert_eq!(select_pytorch_index_url(&mac_mps), None);

        let win_amd = HardwareInfo {
            os: "windows".to_string(),
            gpus: vec![GpuInfo {
                vendor: "amd".to_string(),
                index: 0,
                name: "Radeon RX 7800 XT".to_string(),
                vram_total_mib: 16384,
                vram_free_mib: 14000,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..HardwareInfo::default()
        };
        assert_eq!(classify_pytorch_backend(&win_amd), "cpu");
        assert_eq!(
            select_pytorch_index_url(&win_amd).as_deref(),
            Some(PYTORCH_CPU_INDEX_URL)
        );

        let dir = Path::new("/tmp/state-rocm");
        let files = vec!["model.safetensors".to_string()];
        let steps = tool_steps_for_hw(
            "trellis",
            "3.11",
            Some("torch torchvision trimesh rembg"),
            "microsoft/TRELLIS-image-large",
            &files,
            dir,
            true,
            true,
            &amd_linux,
        );
        assert_eq!(
            steps.len(),
            2,
            "skip_hf_download=true must omit hf download step"
        );
        assert!(
            steps[0].argv.iter().any(|a| a == "--clear"),
            "clear_existing=true must pass --clear to venv creation: {:?}",
            steps[0].argv
        );
        assert!(
            steps[1].argv.iter().any(|a| a == PYTORCH_ROCM_INDEX_URL),
            "AMD Linux PyTorch recipe must pass ROCm wheel index: {:?}",
            steps[1].argv
        );
        assert!(
            steps[1].argv.iter().any(|a| a == PYPI_SIMPLE_URL),
            "PyTorch recipe must keep PyPI simple extra-index-url for pure-Python deps: {:?}",
            steps[1].argv
        );
    }

    #[test]
    fn uv_uses_high_priority_index_flag_while_pip_fallback_uses_index_url() {
        use crate::hardware::{GpuInfo, HardwareInfo};

        let _lock = crate::kit::test_env::lock_env();
        let _no_override = crate::kit::test_env::EnvGuard::remove("LOCAILITY_PYTORCH_INDEX_URL");
        assert_eq!(
            PYTORCH_ROCM_INDEX_URL,
            "https://download.pytorch.org/whl/rocm7.2"
        );

        let amd_linux = HardwareInfo {
            os: "linux".to_string(),
            gpus: vec![GpuInfo {
                vendor: "amd".to_string(),
                index: 0,
                name: "Radeon RX 7900 XTX".to_string(),
                vram_total_mib: 24576,
                vram_free_mib: 20000,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..HardwareInfo::default()
        };

        let venv = Path::new("/tmp/locaility-uv-idx-prec/tools/wan");
        let uv_steps = tool_steps_for_hw_at_venv_with_uv(
            venv,
            "3.11",
            Some("diffusers torch"),
            "acme/wan",
            &[],
            true,
            true,
            &amd_linux,
            true,
        );
        let uv_argv = &uv_steps[1].argv;
        assert_eq!(uv_argv[0], "uv");
        assert!(
            uv_argv
                .windows(2)
                .any(|w| w[0] == "--index" && w[1] == PYTORCH_ROCM_INDEX_URL),
            "uv pip install must pass --index <rocm> so PyTorch index has priority over PyPI: {uv_argv:?}"
        );
        assert!(
            uv_argv
                .windows(2)
                .any(|w| w[0] == "--default-index" && w[1] == PYPI_SIMPLE_URL),
            "uv pip install must pass --default-index https://pypi.org/simple: {uv_argv:?}"
        );
        assert!(
            !uv_argv
                .iter()
                .any(|a| a == "--index-url" || a == "--extra-index-url"),
            "uv pip install must NOT pass --index-url/--extra-index-url (inverts index precedence in uv): {uv_argv:?}"
        );

        let pip_steps = tool_steps_for_hw_at_venv_with_uv(
            venv,
            "python3",
            Some("diffusers torch"),
            "acme/wan",
            &[],
            true,
            true,
            &amd_linux,
            false,
        );
        let pip_argv = &pip_steps[1].argv;
        assert!(
            pip_argv
                .windows(2)
                .any(|w| w[0] == "--index-url" && w[1] == PYTORCH_ROCM_INDEX_URL)
                && pip_argv
                    .windows(2)
                    .any(|w| w[0] == "--extra-index-url" && w[1] == PYPI_SIMPLE_URL),
            "pip fallback must retain --index-url + --extra-index-url: {pip_argv:?}"
        );
    }
}
