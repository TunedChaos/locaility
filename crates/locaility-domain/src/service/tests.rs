// crates/locaility-domain/src/service/tests.rs
//! Unit tests for service unit rendering, linger parsing, restart classification,
//! and the `locaility service` CLI surface. Rendering tests are pure; CLI tests
//! run against a temporary HOME so nothing touches the real service manager.

use std::path::Path;

use serde_json::json;

use super::cmd_service;
use super::linger::{parse_linger_output, LingerState};
use super::render::{
    node_subcommand, render_launchd_plist, render_node_launchd_plist, render_node_systemd_unit,
    render_systemd_unit, service_file_path_for, unit_file_name, NodeOpts, Scope, Target,
    DEFAULT_NODE_PORT, GATEWAY_UNIT, NODE_UNIT,
};
use super::update_restart::{
    classify_node_restart, classify_restart, node_unit_port, NodeRestartDecision, RestartDecision,
};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn node_opts(advertise: Option<&str>, downloads: bool) -> NodeOpts {
    NodeOpts {
        port: DEFAULT_NODE_PORT,
        advertise_host: advertise.map(str::to_string),
        token_env: "LOCAILITY_NODE_TOKEN".to_string(),
        allow_downloads: downloads,
    }
}

#[test]
fn gateway_unit_user_scope() {
    let unit = render_systemd_unit(
        "/opt/bin/locaility-gateway",
        "/var/lib/locaility",
        Scope::User,
        None,
    );
    assert!(unit.contains("StartLimitIntervalSec=0\n"));
    assert!(unit.contains("After=network-online.target\n"));
    assert!(unit.contains("Wants=network-online.target\n"));
    assert!(unit.contains("Environment=\"MALLOC_ARENA_MAX=2\"\n"));
    assert!(unit.contains("LimitNOFILE=65536\n"));
    assert!(unit.contains("EnvironmentFile=-%h/.config/locaility/remote-node.env\n"));
    assert!(unit.contains("ExecStart=/opt/bin/locaility-gateway --state-dir /var/lib/locaility\n"));
    assert!(unit.contains("WantedBy=default.target\n"));
    assert!(!unit.contains("User="));
    assert!(!unit.contains("ProtectSystem"));
}

#[test]
fn gateway_unit_system_scope() {
    let unit = render_systemd_unit(
        "/usr/local/bin/locaility-gateway",
        "/var/lib/locaility",
        Scope::System,
        Some("alice"),
    );
    assert!(unit.contains("User=alice\n"));
    assert!(unit.contains("NoNewPrivileges=yes\n"));
    assert!(unit.contains("ProtectSystem=full\n"));
    assert!(unit.contains("ReadWritePaths=/var/lib/locaility\n"));
    assert!(!unit.contains("EnvironmentFile=-/etc/locaility/node.env\n"));
    assert!(unit.contains("EnvironmentFile=-/etc/locaility/remote-node.env\n"));
    assert!(unit.contains("WantedBy=multi-user.target\n"));
    let no_user = render_systemd_unit("/bin/g", "/var/lib/locaility", Scope::System, None);
    assert!(!no_user.contains("User="));
}

#[test]
fn node_unit_user_scope() {
    let unit = render_node_systemd_unit(
        "/opt/bin/locaility-node",
        "/var/lib/locaility",
        Scope::User,
        None,
        &node_opts(None, false),
    );
    assert!(unit.contains("StartLimitIntervalSec=0\n"));
    assert!(unit.contains(
        "ExecStart=/opt/bin/locaility-node --host 0.0.0.0 --port 18770 \
         --state-dir /var/lib/locaility --token-env LOCAILITY_NODE_TOKEN\n"
    ));
    assert!(unit.contains("Environment=\"MALLOC_ARENA_MAX=2\"\n"));
    assert!(unit.contains("LimitNOFILE=65536\n"));
    assert!(unit.contains("EnvironmentFile=-%h/.config/locaility/node.env\n"));
    assert!(!unit.contains("--advertise-host"));
    assert!(!unit.contains("--allow-downloads"));
}

#[test]
fn node_unit_multicall_binary_and_extras() {
    let unit = render_node_systemd_unit(
        "/usr/local/bin/locaility-gateway",
        "/var/lib/locaility",
        Scope::System,
        Some("alice"),
        &node_opts(Some("198.51.100.20"), true),
    );
    assert!(unit.contains(
        "ExecStart=/usr/local/bin/locaility-gateway node --host 0.0.0.0 --port 18770 \
         --advertise-host 198.51.100.20 --state-dir /var/lib/locaility \
         --token-env LOCAILITY_NODE_TOKEN --allow-downloads\n"
    ));
    assert!(unit.contains("EnvironmentFile=-/etc/locaility/node.env\n"));
    assert!(unit.contains("User=alice\n"));
    assert_eq!(node_subcommand("locaility-node"), None);
    assert_eq!(node_subcommand("locaility-node.exe"), None);
    assert_eq!(node_subcommand("locaility"), Some("node"));
}

#[test]
fn node_plist_escapes_values() {
    let plist = render_node_launchd_plist(
        "/tmp/a&b/locaility-gateway",
        "/tmp/st<ate>",
        &node_opts(Some("198.51.100.20 & more"), true),
    );
    assert!(plist.contains("<string>com.locaility.node</string>"));
    assert!(plist.contains("<string>/tmp/a&amp;b/locaility-gateway</string>"));
    assert!(plist.contains("<string>node</string>"));
    assert!(plist.contains("<string>18770</string>"));
    assert!(plist.contains("<string>198.51.100.20 &amp; more</string>"));
    assert!(plist.contains("<string>--allow-downloads</string>"));
    assert!(plist.contains("<string>/tmp/st&lt;ate&gt;/node.log</string>"));
    assert!(!plist.contains("/tmp/a&b"));
}

#[test]
fn gateway_plist_uses_gateway_label_and_log() {
    let plist = render_launchd_plist("/usr/local/bin/locaility-gateway", "/tmp/st");
    assert!(plist.contains("<string>com.locaility.gateway</string>"));
    assert!(plist.contains("<string>/tmp/st/gateway.log</string>"));
    assert!(plist.contains("<string>--state-dir</string>"));
}

#[test]
fn unit_names_and_paths() {
    assert_eq!(unit_file_name(Target::Gateway), Some(GATEWAY_UNIT));
    assert_eq!(unit_file_name(Target::Node), Some(NODE_UNIT));
    assert_eq!(unit_file_name(Target::All), None);
    assert!(service_file_path_for("plan9", Target::Gateway, Scope::User).is_none());
    assert!(service_file_path_for("linux", Target::All, Scope::User).is_none());
    assert!(service_file_path_for("linux", Target::Gateway, Scope::System).is_some());
}

#[test]
fn linger_output_parsing() {
    assert_eq!(parse_linger_output(0, "yes\n"), LingerState::Enabled);
    assert_eq!(parse_linger_output(0, " no "), LingerState::Disabled);
    assert_eq!(
        parse_linger_output(1, "no such user"),
        LingerState::Unavailable("no such user".to_string())
    );
    assert_eq!(
        parse_linger_output(0, "maybe"),
        LingerState::Unavailable("maybe".to_string())
    );
}

#[test]
fn gateway_and_node_restart_classification() {
    let idle = json!({"status":"ok","version":"1.2.3","running":0,"queued":0});
    assert_eq!(
        classify_restart(&idle, "1.2.3", false),
        RestartDecision::UpToDate
    );
    assert_eq!(
        classify_restart(&idle, "1.2.4", true),
        RestartDecision::DryRun
    );
    assert_eq!(
        classify_restart(&idle, "1.2.4", false),
        RestartDecision::Idle
    );
    let busy = json!({"status":"ok","version":"1.2.3","running":2,"queued":1});
    assert_eq!(
        classify_restart(&busy, "1.2.4", false),
        RestartDecision::BusyDeferred {
            running: 2,
            queued: 1
        }
    );

    let node_idle = json!({"status":"ok","version":"1.2.3","busy_slots":0});
    assert_eq!(
        classify_node_restart(&node_idle, "1.2.3", false),
        NodeRestartDecision::UpToDate
    );
    assert_eq!(
        classify_node_restart(&node_idle, "1.2.4", true),
        NodeRestartDecision::DryRun
    );
    assert_eq!(
        classify_node_restart(&node_idle, "1.2.4", false),
        NodeRestartDecision::Idle
    );
    let node_busy = json!({"status":"ok","version":"1.2.3","busy_slots":2});
    assert_eq!(
        classify_node_restart(&node_busy, "1.2.4", false),
        NodeRestartDecision::BusyDeferred { busy: 2 }
    );
}

#[test]
fn node_unit_port_parsing() {
    let base = render_node_systemd_unit(
        "/bin/locaility-node",
        "/tmp/s",
        Scope::User,
        None,
        &node_opts(None, false),
    );
    assert_eq!(node_unit_port(&base), DEFAULT_NODE_PORT);
    let custom = render_node_systemd_unit(
        "/bin/locaility-node",
        "/tmp/s",
        Scope::User,
        None,
        &NodeOpts {
            port: 19001,
            ..node_opts(None, false)
        },
    );
    assert_eq!(node_unit_port(&custom), 19001);
    assert_eq!(node_unit_port("ExecStart=/bin/x --port=4321"), 4321);
    assert_eq!(node_unit_port("no exec line here"), DEFAULT_NODE_PORT);
}

fn with_home<T>(f: impl FnOnce(&Path) -> T) -> T {
    let _lock = lock_env();
    let dir = unique_temp_dir("svc-tests");
    let _h = EnvGuard::set("HOME", &dir);
    let _p = EnvGuard::set("USERPROFILE", &dir);
    let out = f(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

#[test]
fn install_dry_run_and_restart_exit_codes() {
    with_home(|home| {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert_eq!(
                cmd_service(
                    &["install", "--dry-run", "--bin", "/nonexistent/bin"].map(String::from),
                    home
                ),
                0
            );
            assert_eq!(
                cmd_service(
                    &[
                        "install",
                        "--dry-run",
                        "--all",
                        "--port",
                        "19001",
                        "--bin",
                        "/nonexistent/bin"
                    ]
                    .map(String::from),
                    home
                ),
                0
            );
            assert_eq!(cmd_service(&["restart"].map(String::from), home), 3);
            assert_eq!(
                cmd_service(&["restart", "--node"].map(String::from), home),
                3
            );
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            assert_eq!(
                cmd_service(
                    &["install", "--dry-run", "--bin", "/nonexistent/bin"].map(String::from),
                    home
                ),
                1
            );
            assert_eq!(cmd_service(&["restart"].map(String::from), home), 1);
        }
        assert!(!home
            .join(".config/systemd/user")
            .join(GATEWAY_UNIT)
            .exists());
        assert!(!home.join(".config/systemd/user").join(NODE_UNIT).exists());
        assert_eq!(cmd_service(&["frobnicate"].map(String::from), home), 2);
        assert_eq!(
            cmd_service(&["restart", "--nope"].map(String::from), home),
            2
        );
    });
}
