// gateway/src/harness/prereqs.rs
//! Prerequisite detection, zero-sudo-first installer resolution, and two-stage
//! user consent enforcement for CLI and headless Dashboard harness workflows.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

#[cfg(test)]
#[path = "prereqs_tests.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PkgManager {
    Pacman,
    Apt,
    Dnf,
    Zypper,
    Apk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPlatform {
    pub os: HostOs,
    pub pkg_manager: Option<PkgManager>,
    pub has_brew: bool,
    pub has_winget: bool,
    pub has_scoop: bool,
    pub has_uv: bool,
    pub has_python3: bool,
}

impl HostPlatform {
    #[allow(dead_code)]
    pub fn detect() -> Self {
        let path_dirs = current_path_dirs();
        let home = current_home_dir();
        Self::detect_with_env(&path_dirs, home.as_deref())
    }

    pub fn detect_with_env(path_dirs: &[PathBuf], home: Option<&Path>) -> Self {
        let os = if cfg!(target_os = "linux") {
            HostOs::Linux
        } else if cfg!(target_os = "macos") {
            HostOs::MacOs
        } else if cfg!(target_os = "windows") {
            HostOs::Windows
        } else {
            HostOs::Other
        };
        let has_bin = |b: &str| detect_binary_in(b, path_dirs, home).is_some();
        let pkg_manager = if os == HostOs::Linux {
            [
                ("pacman", PkgManager::Pacman),
                ("apt-get", PkgManager::Apt),
                ("dnf", PkgManager::Dnf),
                ("zypper", PkgManager::Zypper),
                ("apk", PkgManager::Apk),
            ]
            .into_iter()
            .find_map(|(bin, mgr)| has_bin(bin).then_some(mgr))
        } else {
            None
        };
        Self {
            os,
            pkg_manager,
            has_brew: (os == HostOs::MacOs || os == HostOs::Linux) && has_bin("brew"),
            has_winget: os == HostOs::Windows && has_bin("winget"),
            has_scoop: os == HostOs::Windows && has_bin("scoop"),
            has_uv: detect_prereq_in("uv", path_dirs, home).is_some(),
            has_python3: detect_prereq_in("python3", path_dirs, home).is_some(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrereqInstallStep {
    pub id: String,
    pub satisfies: Vec<String>,
    pub cmd: String,
    pub requires_sudo: bool,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrereqStatus {
    pub id: String,
    pub satisfied: bool,
    pub binary_path: Option<PathBuf>,
    pub install_step: Option<PrereqInstallStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrereqReport {
    pub statuses: Vec<PrereqStatus>,
    pub missing: Vec<String>,
    pub steps: Vec<PrereqInstallStep>,
    pub any_requires_sudo: bool,
    pub cli_fallback_cmd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentMode {
    Interactive,
    Headless { allow_install_prereqs: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadlessPrereqOutcome {
    pub ok: bool,
    pub requires_sudo: bool,
    pub executed: Vec<String>,
    pub cli_fallback_cmd: Option<String>,
    pub message: String,
}

pub fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(unix)]
fn system_extra_path_dirs() -> Vec<PathBuf> {
    ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/go/bin"]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

#[cfg(not(unix))]
fn system_extra_path_dirs() -> Vec<PathBuf> {
    Vec::new()
}

pub fn current_path_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    for sys in system_extra_path_dirs() {
        if !dirs.contains(&sys) {
            dirs.push(sys);
        }
    }
    dirs
}

pub fn user_search_dirs(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir {
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".local/share/fnm/aliases/default/bin",
            ".fnm/aliases/default/bin",
            ".nvm/current/bin",
            ".volta/bin",
            ".local/share/pnpm",
            ".bun/bin",
            "go/bin",
            ".pyenv/shims",
        ] {
            dirs.push(home.join(rel));
        }
    }
    dirs
}

pub fn augmented_user_path(home_dir: Option<&Path>) -> OsString {
    let mut all = user_search_dirs(home_dir);
    for p in current_path_dirs() {
        if !all.contains(&p) {
            all.push(p);
        }
    }
    std::env::join_paths(all).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

fn candidate_binaries(id: &str) -> &'static [&'static str] {
    match id {
        "python3" | "python" => &["python3", "python"],
        "uv" => &["uv"],
        "uvx" => &["uvx", "uv"],
        "node" => &["node"],
        "npm" => &["npm"],
        "npx" => &["npx"],
        "pipx" => &["pipx"],
        "cargo" | "rust" => &["cargo"],
        "go" | "golang" => &["go"],
        "git" => &["git"],
        "curl" => &["curl"],
        "docker" => &["docker"],
        _ => &[],
    }
}

fn canonical_step_group(id: &str) -> &str {
    match id {
        "uv" | "uvx" => "uv",
        "node" | "npm" | "npx" => "node",
        "python3" | "python" => "python3",
        "cargo" | "rust" => "cargo",
        "go" | "golang" => "go",
        other => other,
    }
}

fn detect_binary_in(bin: &str, path_dirs: &[PathBuf], home_dir: Option<&Path>) -> Option<PathBuf> {
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
        let exe = dir.join(format!("{bin}.exe"));
        exe.is_file().then_some(exe)
    };
    for dir in path_dirs {
        if let Some(found) = check_dir(dir) {
            return Some(found);
        }
    }
    for dir in user_search_dirs(home_dir) {
        if home_dir.is_none() && path_dirs.is_empty() {
            break;
        }
        if let Some(h) = home_dir {
            if path_dirs.is_empty() && !dir.starts_with(h) {
                continue;
            }
        }
        if let Some(found) = check_dir(&dir) {
            return Some(found);
        }
    }
    None
}

pub fn detect_prereq_in(
    id: &str,
    path_dirs: &[PathBuf],
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    let bins = candidate_binaries(id);
    if bins.is_empty() {
        return detect_binary_in(id, path_dirs, home_dir);
    }
    bins.iter()
        .find_map(|bin| detect_binary_in(bin, path_dirs, home_dir))
}

fn linux_pkg_cmd(mgr: PkgManager, group: &str) -> (String, bool, String) {
    let pkg = match (mgr, group) {
        (_, "curl") => "curl",
        (_, "git") => "git",
        (PkgManager::Apt, "go") => "golang-go",
        (PkgManager::Dnf, "go") => "golang",
        (_, "go") => "go",
        (PkgManager::Apt, "docker") => "docker.io",
        (_, "docker") => "docker",
        (PkgManager::Pacman, "pipx") => "python-pipx",
        (PkgManager::Zypper, "pipx") => "python3-pipx",
        (_, "pipx") => "pipx",
        (PkgManager::Pacman, "python3") => "python",
        (_, "python3") => "python3",
        (_, "node") => "nodejs npm",
        (_, "cargo") => "cargo",
        (_, other) => other,
    };
    let (cmd, method) = match mgr {
        PkgManager::Pacman => (
            format!("sudo pacman -S --needed --noconfirm {pkg}"),
            "pacman",
        ),
        PkgManager::Apt => (
            format!("sudo apt-get update && sudo apt-get install -y {pkg}"),
            "apt",
        ),
        PkgManager::Dnf => (format!("sudo dnf install -y {pkg}"), "dnf"),
        PkgManager::Zypper => (format!("sudo zypper install -y {pkg}"), "zypper"),
        PkgManager::Apk => (format!("sudo apk add {pkg}"), "apk"),
    };
    (cmd, true, method.to_string())
}

fn resolve_group_step(
    group: &str,
    satisfies: Vec<String>,
    platform: &HostPlatform,
    uv_available_or_queued: bool,
) -> PrereqInstallStep {
    let (cmd, requires_sudo, method) = match group {
        "uv" if platform.os == HostOs::Windows => (
            "powershell -ExecutionPolicy ByPass -c \"irm https://astral.sh/uv/install.ps1 | iex\""
                .to_string(),
            false,
            "user-bootstrap".to_string(),
        ),
        "uv" => (
            "curl -LsSf https://astral.sh/uv/install.sh | sh".to_string(),
            false,
            "user-bootstrap".to_string(),
        ),
        "cargo" if platform.os == HostOs::Windows && platform.has_winget => (
            "winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements".to_string(),
            false,
            "winget".to_string(),
        ),
        "cargo" if platform.os == HostOs::Windows => {
            ("scoop install rustup".to_string(), false, "scoop".to_string())
        }
        "cargo" => (
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path".to_string(),
            false,
            "rustup".to_string(),
        ),
        "node" if platform.os == HostOs::Windows && platform.has_winget => (
            "winget install --id OpenJS.NodeJS.LTS -e --accept-source-agreements --accept-package-agreements".to_string(),
            false,
            "winget".to_string(),
        ),
        "node" if platform.os == HostOs::Windows => (
            "scoop install nodejs-lts".to_string(),
            false,
            "scoop".to_string(),
        ),
        "node" if platform.has_brew => ("brew install node".to_string(), false, "brew".to_string()),
        "node" => (
            "curl -fsSL https://fnm.vercel.app/install | bash -s -- --skip-shell && \"$HOME/.local/share/fnm/fnm\" install --lts && \"$HOME/.local/share/fnm/fnm\" default lts-latest".to_string(),
            false,
            "fnm".to_string(),
        ),
        "python3" if uv_available_or_queued || platform.has_uv => (
            "uv python install 3.12 --default".to_string(),
            false,
            "uv-python".to_string(),
        ),
        "python3" if platform.has_brew => (
            "brew install python@3.12".to_string(),
            false,
            "brew".to_string(),
        ),
        "python3" if platform.os == HostOs::Windows && platform.has_winget => (
            "winget install --id Python.Python.3.12 -e --accept-source-agreements --accept-package-agreements".to_string(),
            false,
            "winget".to_string(),
        ),
        "python3" => match platform.pkg_manager {
            Some(mgr) => linux_pkg_cmd(mgr, "python3"),
            None => (
                "curl -LsSf https://astral.sh/uv/install.sh | sh && \"$HOME/.local/bin/uv\" python install 3.12 --default".to_string(),
                false,
                "uv-python".to_string(),
            ),
        },
        "pipx" if platform.has_brew => ("brew install pipx".to_string(), false, "brew".to_string()),
        "pipx" => match platform.pkg_manager {
            Some(mgr) => linux_pkg_cmd(mgr, "pipx"),
            None => (
                "python3 -m pip install --user pipx".to_string(),
                false,
                "pip-user".to_string(),
            ),
        },
        other if platform.has_brew => {
            let cmd = if other == "docker" {
                "brew install --cask docker".to_string()
            } else {
                format!("brew install {other}")
            };
            (cmd, false, "brew".to_string())
        }
        other if platform.os == HostOs::Windows && platform.has_winget => {
            let winget_id = match other {
                "curl" => "cURL.cURL",
                "git" => "Git.Git",
                "go" => "GoLang.Go",
                "docker" => "Docker.DockerDesktop",
                _ => other,
            };
            (
                format!("winget install --id {winget_id} -e --accept-source-agreements --accept-package-agreements"),
                false,
                "winget".to_string(),
            )
        }
        other if platform.os == HostOs::Windows && platform.has_scoop => {
            (format!("scoop install {other}"), false, "scoop".to_string())
        }
        other => match platform.pkg_manager {
            Some(mgr) => linux_pkg_cmd(mgr, other),
            None => (
                format!("# manual prerequisite required: install '{other}' on PATH"),
                true,
                "manual".to_string(),
            ),
        },
    };
    PrereqInstallStep {
        id: group.to_string(),
        satisfies,
        cmd,
        requires_sudo,
        method,
    }
}

pub fn plan_prereqs_with_env(
    harness_id: Option<&str>,
    prereq_ids: &[String],
    platform: &HostPlatform,
    path_dirs: &[PathBuf],
    home_dir: Option<&Path>,
) -> PrereqReport {
    if prereq_ids.is_empty() {
        return PrereqReport {
            statuses: Vec::new(),
            missing: Vec::new(),
            steps: Vec::new(),
            any_requires_sudo: false,
            cli_fallback_cmd: None,
        };
    }
    let mut statuses = Vec::new();
    let mut missing = Vec::new();
    let mut missing_groups: Vec<(String, Vec<String>)> = Vec::new();

    for raw_id in prereq_ids {
        let id = raw_id.trim().to_string();
        if id.is_empty() {
            continue;
        }
        let binary_path = detect_prereq_in(&id, path_dirs, home_dir);
        let satisfied = binary_path.is_some();
        if !satisfied {
            missing.push(id.clone());
            let group = canonical_step_group(&id).to_string();
            if let Some((_, members)) = missing_groups.iter_mut().find(|(g, _)| g == &group) {
                if !members.contains(&id) {
                    members.push(id.clone());
                }
            } else {
                missing_groups.push((group, vec![id.clone()]));
            }
        }
        statuses.push(PrereqStatus {
            id,
            satisfied,
            binary_path,
            install_step: None,
        });
    }

    let uv_ready = platform.has_uv
        || detect_prereq_in("uv", path_dirs, home_dir).is_some()
        || missing_groups.iter().any(|(g, _)| g == "uv");

    let mut steps: Vec<PrereqInstallStep> = missing_groups
        .into_iter()
        .map(|(group, members)| resolve_group_step(&group, members, platform, uv_ready))
        .collect();

    let needs_curl = platform.os != HostOs::Windows
        && steps
            .iter()
            .any(|s| s.id != "curl" && s.cmd.contains("curl "));
    if needs_curl
        && detect_prereq_in("curl", path_dirs, home_dir).is_none()
        && !steps.iter().any(|s| s.id == "curl")
    {
        let curl_step = resolve_group_step("curl", vec!["curl".to_string()], platform, uv_ready);
        if !missing.contains(&"curl".to_string()) {
            missing.insert(0, "curl".to_string());
        }
        steps.insert(0, curl_step);
    }

    steps.sort_by_key(|s| match s.id.as_str() {
        "curl" => 0usize,
        "uv" => 1usize,
        _ => 2usize,
    });

    for st in &mut statuses {
        if !st.satisfied {
            let grp = canonical_step_group(&st.id);
            st.install_step = steps.iter().find(|s| s.id == grp).cloned();
        }
    }

    let any_requires_sudo = steps.iter().any(|s| s.requires_sudo);
    let cli_fallback_cmd = if missing.is_empty() {
        None
    } else if let Some(hid) = harness_id {
        Some(format!(
            "locaility harness select {hid} --install --install-prereqs"
        ))
    } else {
        Some("locaility harness prereqs --install-prereqs".to_string())
    };

    PrereqReport {
        statuses,
        missing,
        steps,
        any_requires_sudo,
        cli_fallback_cmd,
    }
}

pub fn check_prereqs(harness_id: Option<&str>, prereq_ids: &[String]) -> PrereqReport {
    let path_dirs = current_path_dirs();
    let home_dir = current_home_dir();
    let platform = HostPlatform::detect_with_env(&path_dirs, home_dir.as_deref());
    plan_prereqs_with_env(
        harness_id,
        prereq_ids,
        &platform,
        &path_dirs,
        home_dir.as_deref(),
    )
}

pub fn run_cmd_with_augmented_path(cmd: &str) -> Result<(), String> {
    let home = current_home_dir();
    let mut proc = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    proc.env("PATH", augmented_user_path(home.as_deref()));
    let out = proc
        .output()
        .map_err(|e| format!("cannot run prerequisite command: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(format!("command failed ({}): {}", out.status, detail));
    }
    Ok(())
}

pub fn ensure_prereqs_with_runner<F, R>(
    report: &PrereqReport,
    mode: ConsentMode,
    dry_run: bool,
    mut confirm_fn: F,
    mut runner_fn: R,
) -> Result<Vec<String>, String>
where
    F: FnMut(&PrereqReport) -> bool,
    R: FnMut(&str) -> Result<(), String>,
{
    if report.steps.is_empty() {
        return Ok(Vec::new());
    }
    match mode {
        ConsentMode::Headless {
            allow_install_prereqs: false,
        } => {
            return Err(format!(
                "missing prerequisites ({}); re-run with --install-prereqs to allow prerequisite installation",
                report.missing.join(", ")
            ));
        }
        ConsentMode::Headless {
            allow_install_prereqs: true,
        } => {}
        ConsentMode::Interactive => {
            if !confirm_fn(report) {
                return Err("prerequisite installation declined by user".to_string());
            }
        }
    }
    let mut cmds = Vec::with_capacity(report.steps.len());
    for step in &report.steps {
        cmds.push(step.cmd.clone());
        if !dry_run {
            runner_fn(&step.cmd)?;
        }
    }
    Ok(cmds)
}

pub fn ensure_prereqs_cli(
    harness_id: Option<&str>,
    prereq_ids: &[String],
    allow_install_prereqs: bool,
    dry_run: bool,
) -> Result<PrereqReport, String> {
    let report = check_prereqs(harness_id, prereq_ids);
    if report.steps.is_empty() {
        return Ok(report);
    }
    let mode = if allow_install_prereqs {
        ConsentMode::Headless {
            allow_install_prereqs: true,
        }
    } else if std::io::stdin().is_terminal() {
        ConsentMode::Interactive
    } else {
        ConsentMode::Headless {
            allow_install_prereqs: false,
        }
    };
    let _ = ensure_prereqs_with_runner(
        &report,
        mode,
        dry_run,
        |rep| {
            println!("Missing prerequisites ({}):", rep.missing.join(", "));
            for step in &rep.steps {
                let scope = if step.requires_sudo {
                    "[sudo]"
                } else {
                    "[user-space]"
                };
                println!("  {scope} {}: {}", step.id, step.cmd);
            }
            super::cli::confirm("Install these prerequisites now?")
        },
        |cmd| {
            println!("  running prereq: {cmd}");
            run_cmd_with_augmented_path(cmd)
        },
    )?;
    if dry_run {
        for step in &report.steps {
            println!("  would run prerequisite command: {}", step.cmd);
        }
    }
    Ok(report)
}

pub fn execute_headless_zero_sudo_with_runner<R>(
    report: &PrereqReport,
    dry_run: bool,
    mut runner_fn: R,
) -> Result<HeadlessPrereqOutcome, String>
where
    R: FnMut(&str) -> Result<(), String>,
{
    if report.steps.is_empty() {
        return Ok(HeadlessPrereqOutcome {
            ok: true,
            requires_sudo: false,
            executed: Vec::new(),
            cli_fallback_cmd: None,
            message: "all prerequisites satisfied".to_string(),
        });
    }
    if report.any_requires_sudo {
        return Ok(HeadlessPrereqOutcome {
            ok: false,
            requires_sudo: true,
            executed: Vec::new(),
            cli_fallback_cmd: report.cli_fallback_cmd.clone(),
            message: format!(
                "prerequisites ({}) require sudo; run the CLI command in an interactive terminal",
                report.missing.join(", ")
            ),
        });
    }
    let mut executed = Vec::with_capacity(report.steps.len());
    for step in &report.steps {
        executed.push(step.cmd.clone());
        if !dry_run {
            runner_fn(&step.cmd)?;
        }
    }
    Ok(HeadlessPrereqOutcome {
        ok: true,
        requires_sudo: false,
        executed,
        cli_fallback_cmd: None,
        message: if dry_run {
            "dry-run: zero-sudo prerequisite plan ready".to_string()
        } else {
            "installed zero-sudo prerequisites".to_string()
        },
    })
}

pub fn execute_headless_zero_sudo(
    report: &PrereqReport,
    dry_run: bool,
) -> Result<HeadlessPrereqOutcome, String> {
    execute_headless_zero_sudo_with_runner(report, dry_run, run_cmd_with_augmented_path)
}
