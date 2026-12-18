// gateway/src/finder/tool_recipe.rs
//! Native tool-recipe support for `llm-find get`: the venv, pip, and weight-download
//! steps for kind=tool capabilities, plus registration in the config "tools" map.
//! Mirrors `tool_cmds`/`register_tool` in src/locaility/finder/actions.py.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::finder::actions::{
    hf_cmd_argv, hf_cmd_display, run_download_cmd, save_config_with_backup,
};
use crate::finder::{FindError, GIB};
use crate::runtime;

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

/// Build the ordered steps for a tool recipe: create the venv (uv when available, else
/// `python -m venv`), optionally install pip packages, then download the weight files.
pub fn tool_steps(
    name: &str,
    py: &str,
    pip: Option<&str>,
    repo: &str,
    files: &[String],
    state_dir: &Path,
) -> Vec<ToolStep> {
    let venv = tool_venv_dir(state_dir, name);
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
    let mut steps = Vec::new();
    if runtime::which("uv").is_some() {
        // uv: fast, and can fetch the Python version a recipe asks for.
        steps.push(ToolStep {
            argv: vec![
                "uv".into(),
                "venv".into(),
                "--python".into(),
                py.into(),
                venv_s.clone(),
            ],
            extra_env: Vec::new(),
            display: format!("{nice}uv venv --python {py} {venv_s}"),
        });
        if let Some(p) = pip {
            let vpy = venv_python_path(&venv).display().to_string();
            let mut argv = vec![
                "uv".into(),
                "pip".into(),
                "install".into(),
                "--python".into(),
                vpy.clone(),
            ];
            argv.extend(p.split_whitespace().map(str::to_string));
            steps.push(ToolStep {
                argv,
                extra_env: vec![("UV_CONCURRENT_DOWNLOADS".into(), "1".into())],
                display: format!(
                    "env UV_CONCURRENT_DOWNLOADS=1 {nice}{io}uv pip install --python {vpy} {p}"
                ),
            });
        }
    } else {
        let pybin = runtime::which(py)
            .unwrap_or_else(|| PathBuf::from("python3"))
            .display()
            .to_string();
        steps.push(ToolStep {
            argv: vec![pybin.clone(), "-m".into(), "venv".into(), venv_s.clone()],
            extra_env: Vec::new(),
            display: format!("{nice}{pybin} -m venv {venv_s}"),
        });
        if let Some(p) = pip {
            let vpy = venv_python_path(&venv).display().to_string();
            let mut argv = vec![vpy.clone(), "-m".into(), "pip".into(), "install".into()];
            argv.extend(p.split_whitespace().map(str::to_string));
            steps.push(ToolStep {
                argv,
                extra_env: Vec::new(),
                display: format!("{nice}{io}{vpy} -m pip install {p}"),
            });
        }
    }
    steps.push(ToolStep {
        argv: hf_cmd_argv(repo, files),
        extra_env: vec![("HF_XET_NUM_CONCURRENT_RANGE_GETS".into(), "4".into())],
        display: hf_cmd_display(repo, files),
    });
    steps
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
    tools.insert(
        args.name.to_string(),
        json!({
            "capabilities": [args.cap],
            "runtime": "python-venv",
            "venv": tool_venv_dir(args.state_dir, args.name).display().to_string(),
            "model_repo": args.repo,
            "size_gib": ((args.size_bytes as f64 / GIB) * 100.0).round() / 100.0,
            "run": args.run,
            "added_by": "llm-find",
            "added": args.date,
        }),
    );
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
        // No pip: exactly the venv step plus the download step.
        let no_pip = tool_steps("t", "python3", None, "acme/tool-7B", &files, dir);
        assert_eq!(no_pip.len(), 2);
        // With pip: split multiple packages into separate argv elements.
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
        // The final step is always the hf download with the xet env cap.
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
}
