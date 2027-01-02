// crates/locaility-domain/src/harness/prereqs_tests.rs
//! Unit tests for prerequisite detection, zero-sudo installers, OS fallback,
//! and two-stage consent enforcement.

use super::*;

fn touch_exec(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn detects_binaries_across_user_space_dirs() {
    let root = std::env::temp_dir().join("locaility-prereqs-user-dirs");
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let empty_path: Vec<PathBuf> = Vec::new();

    touch_exec(&home.join(".local/bin/uv"));
    touch_exec(&home.join(".cargo/bin/cargo"));
    touch_exec(&home.join(".local/share/fnm/aliases/default/bin/node"));
    touch_exec(&home.join(".local/share/fnm/aliases/default/bin/npm"));
    touch_exec(&home.join("go/bin/go"));

    assert_eq!(
        detect_prereq_in("uv", &empty_path, Some(&home)),
        Some(home.join(".local/bin/uv"))
    );
    assert_eq!(
        detect_prereq_in("cargo", &empty_path, Some(&home)),
        Some(home.join(".cargo/bin/cargo"))
    );
    assert_eq!(
        detect_prereq_in("node", &empty_path, Some(&home)),
        Some(home.join(".local/share/fnm/aliases/default/bin/node"))
    );
    assert_eq!(
        detect_prereq_in("npm", &empty_path, Some(&home)),
        Some(home.join(".local/share/fnm/aliases/default/bin/npm"))
    );
    assert_eq!(
        detect_prereq_in("go", &empty_path, Some(&home)),
        Some(home.join("go/bin/go"))
    );
    assert_eq!(detect_prereq_in("docker", &empty_path, Some(&home)), None);
    assert!(
        user_search_dirs(Some(&home))
            .iter()
            .all(|d| d.starts_with(&home)),
        "user_search_dirs must remain strictly scoped to home_dir"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn prefers_zero_sudo_installers_and_deduplicates_steps() {
    let root = std::env::temp_dir().join("locaility-prereqs-zero-sudo");
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let bin_dir = root.join("sysbin");
    touch_exec(&bin_dir.join("curl"));

    let platform = HostPlatform {
        os: HostOs::Linux,
        pkg_manager: Some(PkgManager::Pacman),
        has_brew: false,
        has_winget: false,
        has_scoop: false,
        has_uv: false,
        has_python3: false,
    };
    let ids: Vec<String> = ["curl", "uv", "uvx", "python3", "cargo", "node", "npm"]
        .into_iter()
        .map(String::from)
        .collect();

    let report = plan_prereqs_with_env(
        Some("aider"),
        &ids,
        &platform,
        std::slice::from_ref(&bin_dir),
        Some(&home),
    );

    assert!(!report.any_requires_sudo);
    assert!(!report.missing.contains(&"curl".to_string()));
    assert_eq!(report.steps.len(), 4);
    assert!(report.steps.iter().all(|s| !s.requires_sudo));
    assert!(report
        .steps
        .iter()
        .any(|s| s.id == "uv" && s.cmd.contains("astral.sh/uv/install.sh")));
    assert!(report
        .steps
        .iter()
        .any(|s| s.id == "python3" && s.cmd.contains("uv python install 3.12")));
    assert!(report.steps.iter().any(|s| {
        s.id == "cargo" && s.cmd.contains("sh.rustup.rs") && s.cmd.contains("--no-modify-path")
    }));
    assert!(report
        .steps
        .iter()
        .any(|s| s.id == "node" && s.cmd.contains("fnm")));

    let win_platform = HostPlatform {
        os: HostOs::Windows,
        pkg_manager: None,
        has_brew: false,
        has_winget: true,
        has_scoop: false,
        has_uv: false,
        has_python3: false,
    };
    let win_report = plan_prereqs_with_env(
        Some("opencode"),
        &["node".to_string(), "npm".to_string()],
        &win_platform,
        &[],
        None,
    );
    assert!(!win_report.any_requires_sudo);
    assert_eq!(win_report.steps.len(), 1);
    assert!(win_report.steps[0].cmd.contains("OpenJS.NodeJS.LTS"));

    let brew_platform = HostPlatform {
        os: HostOs::MacOs,
        pkg_manager: None,
        has_brew: true,
        has_winget: false,
        has_scoop: false,
        has_uv: true,
        has_python3: true,
    };
    let brew_report = plan_prereqs_with_env(
        Some("crush"),
        &["go".to_string()],
        &brew_platform,
        &[],
        None,
    );
    assert!(!brew_report.any_requires_sudo);
    assert_eq!(brew_report.steps[0].cmd, "brew install go");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn falls_back_to_os_package_manager_with_requires_sudo_and_orders_curl_first() {
    let apt_platform = HostPlatform {
        os: HostOs::Linux,
        pkg_manager: Some(PkgManager::Apt),
        has_brew: false,
        has_winget: false,
        has_scoop: false,
        has_uv: false,
        has_python3: false,
    };
    let ids: Vec<String> = ["uv", "curl", "git", "go", "docker", "pipx"]
        .into_iter()
        .map(String::from)
        .collect();

    let report = plan_prereqs_with_env(Some("aider"), &ids, &apt_platform, &[], None);
    assert!(report.any_requires_sudo);
    assert_eq!(report.steps.first().map(|s| s.id.as_str()), Some("curl"));
    assert!(report.steps[0].requires_sudo);
    assert!(report
        .steps
        .iter()
        .any(|s| s.id == "go" && s.requires_sudo && s.cmd.contains("golang-go")));
    assert!(report
        .steps
        .iter()
        .any(|s| s.id == "docker" && s.requires_sudo && s.cmd.contains("docker.io")));
    assert_eq!(
        report.cli_fallback_cmd.as_deref(),
        Some("locaility harness select aider --install --install-prereqs")
    );

    let pac_platform = HostPlatform {
        pkg_manager: Some(PkgManager::Pacman),
        ..apt_platform
    };
    let pac_report = plan_prereqs_with_env(
        Some("gptme"),
        &["pipx".to_string()],
        &pac_platform,
        &[],
        None,
    );
    assert!(pac_report.any_requires_sudo);
    assert!(pac_report.steps[0].cmd.contains("python-pipx"));
}

#[test]
fn enforces_two_stage_consent_in_headless_and_interactive_cli() {
    let platform = HostPlatform {
        os: HostOs::Linux,
        pkg_manager: Some(PkgManager::Pacman),
        has_brew: false,
        has_winget: false,
        has_scoop: false,
        has_uv: false,
        has_python3: false,
    };
    let root = std::env::temp_dir().join("locaility-prereqs-consent");
    let _ = std::fs::remove_dir_all(&root);
    let bin_dir = root.join("bin");
    touch_exec(&bin_dir.join("curl"));

    let report = plan_prereqs_with_env(
        Some("aider"),
        &["uv".to_string()],
        &platform,
        std::slice::from_ref(&bin_dir),
        None,
    );
    assert_eq!(report.missing, vec!["uv".to_string()]);

    let mut ran = Vec::new();
    let err = ensure_prereqs_with_runner(
        &report,
        ConsentMode::Headless {
            allow_install_prereqs: false,
        },
        false,
        |_| true,
        |cmd| {
            ran.push(cmd.to_string());
            Ok(())
        },
    )
    .unwrap_err();
    assert!(err.contains("--install-prereqs"));
    assert!(ran.is_empty());

    let err_declined = ensure_prereqs_with_runner(
        &report,
        ConsentMode::Interactive,
        false,
        |_| false,
        |cmd| {
            ran.push(cmd.to_string());
            Ok(())
        },
    )
    .unwrap_err();
    assert!(err_declined.contains("declined"));
    assert!(ran.is_empty());

    let executed = ensure_prereqs_with_runner(
        &report,
        ConsentMode::Headless {
            allow_install_prereqs: true,
        },
        false,
        |_| false,
        |cmd| {
            ran.push(cmd.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(executed.len(), 1);
    assert_eq!(ran.len(), 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn headless_daemon_refuses_sudo_and_executes_zero_sudo_plans() {
    let sudo_platform = HostPlatform {
        os: HostOs::Linux,
        pkg_manager: Some(PkgManager::Pacman),
        has_brew: false,
        has_winget: false,
        has_scoop: false,
        has_uv: false,
        has_python3: false,
    };
    let sudo_report = plan_prereqs_with_env(
        Some("aider"),
        &["git".to_string()],
        &sudo_platform,
        &[],
        None,
    );
    let mut ran = Vec::new();
    let outcome = execute_headless_zero_sudo_with_runner(&sudo_report, false, |cmd| {
        ran.push(cmd.to_string());
        Ok(())
    })
    .unwrap();
    assert!(!outcome.ok);
    assert!(outcome.requires_sudo);
    assert!(ran.is_empty());
    assert_eq!(
        outcome.cli_fallback_cmd.as_deref(),
        Some("locaility harness select aider --install --install-prereqs")
    );

    let root = std::env::temp_dir().join("locaility-prereqs-daemon-ok");
    let _ = std::fs::remove_dir_all(&root);
    let bin_dir = root.join("bin");
    touch_exec(&bin_dir.join("curl"));
    let zero_sudo_report = plan_prereqs_with_env(
        Some("aider"),
        &["uv".to_string()],
        &sudo_platform,
        std::slice::from_ref(&bin_dir),
        None,
    );
    let ok_outcome = execute_headless_zero_sudo_with_runner(&zero_sudo_report, false, |cmd| {
        ran.push(cmd.to_string());
        Ok(())
    })
    .unwrap();
    assert!(ok_outcome.ok);
    assert!(!ok_outcome.requires_sudo);
    assert_eq!(ran.len(), 1);

    let _ = std::fs::remove_dir_all(&root);
}
