// gateway/src/service/render.rs
//! Pure rendering of systemd units and launchd plists for the gateway and the
//! node worker agent, plus service file path resolution. No side effects: every
//! function here is deterministic given its inputs so it can be unit tested.

use std::path::{Path, PathBuf};

pub(crate) const GATEWAY_UNIT: &str = "locaility-gateway.service";
pub(crate) const NODE_UNIT: &str = "locaility-node.service";
pub(crate) const GATEWAY_LAUNCHD_LABEL: &str = "com.locaility.gateway";
pub(crate) const NODE_LAUNCHD_LABEL: &str = "com.locaility.node";

/// Default node listen port (matches `crate::node::DEFAULT_PORT`).
pub(crate) const DEFAULT_NODE_PORT: u16 = 18770;
/// Default env var holding the node bearer token.
pub(crate) const DEFAULT_NODE_TOKEN_ENV: &str = "LOCAILITY_NODE_TOKEN";

/// Which service to install: the gateway, the node worker agent, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Gateway,
    Node,
    All,
}

/// Install scope: per-user (systemd user unit / launchd agent) or system-wide
/// (systemd system unit, Linux only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    User,
    System,
}

/// Node worker agent options baked into the rendered unit.
#[derive(Debug, Clone)]
pub(crate) struct NodeOpts {
    pub port: u16,
    pub advertise_host: Option<String>,
    pub token_env: String,
    pub allow_downloads: bool,
}

impl Default for NodeOpts {
    fn default() -> Self {
        Self {
            port: DEFAULT_NODE_PORT,
            advertise_host: None,
            token_env: DEFAULT_NODE_TOKEN_ENV.to_string(),
            allow_downloads: false,
        }
    }
}

/// Pure: the systemd unit file name for a target, None for `All` (which is
/// installed by rendering each concrete target in turn).
pub(crate) fn unit_file_name(target: Target) -> Option<&'static str> {
    match target {
        Target::Gateway => Some(GATEWAY_UNIT),
        Target::Node => Some(NODE_UNIT),
        Target::All => None,
    }
}

/// Pure: the launchd label for a target, None for `All`.
pub(crate) fn launchd_label(target: Target) -> Option<&'static str> {
    match target {
        Target::Gateway => Some(GATEWAY_LAUNCHD_LABEL),
        Target::Node => Some(NODE_LAUNCHD_LABEL),
        Target::All => None,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Pure: gateway user-scope service file path (backwards-compatible helper).
pub(crate) fn service_file_path(os: &str) -> Option<PathBuf> {
    service_file_path_for(os, Target::Gateway, Scope::User)
}

/// Pure: the service file path for an OS, target, and scope. None when the OS
/// or scope has no service manager (system scope is Linux-only; `All` maps to
/// no single file).
pub(crate) fn service_file_path_for(os: &str, target: Target, scope: Scope) -> Option<PathBuf> {
    let unit = unit_file_name(target)?;
    match (os, scope) {
        ("linux", Scope::System) => Some(PathBuf::from("/etc/systemd/system").join(unit)),
        ("linux", Scope::User) => home_dir().map(|h| h.join(".config/systemd/user").join(unit)),
        ("macos", Scope::User) => {
            let label = launchd_label(target)?;
            home_dir().map(|h| {
                h.join("Library/LaunchAgents")
                    .join(format!("{label}.plist"))
            })
        }
        _ => None,
    }
}

/// XML text escaping for plist values (& first, then < and >).
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Pure: the node subcommand a binary needs. The `locaility-node` multicall
/// link already dispatches to node mode (None); any other binary (the
/// locaility-gateway or locaility multicall links) needs Some("node").
pub(crate) fn node_subcommand(bin: &str) -> Option<&'static str> {
    let name = Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    if stem == "locaility-node" {
        None
    } else {
        Some("node")
    }
}

/// The `User=` line for a system-scope unit, empty for user scope.
fn system_user_line(scope: Scope, service_user: Option<&str>) -> String {
    match scope {
        Scope::System => match service_user {
            Some(u) => format!("User={u}\n"),
            None => String::new(),
        },
        Scope::User => String::new(),
    }
}

/// Sandboxing directives for a system-scope unit, empty for user scope.
/// Uses `ProtectSystem=full` (/usr, /boot, /efi, /etc read-only) so model caches
/// and state directories under the service user's home remain writable.
fn system_sandbox_lines(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "NoNewPrivileges=yes\nPrivateTmp=yes\nProtectSystem=full\n",
        Scope::User => "",
    }
}

/// Pure: render the systemd unit that runs the gateway.
pub(crate) fn render_systemd_unit(
    bin: &str,
    state_dir: &str,
    scope: Scope,
    service_user: Option<&str>,
) -> String {
    let env_file = match scope {
        Scope::User => "-%h/.config/locaility/remote-node.env",
        Scope::System => "-/etc/locaility/remote-node.env",
    };
    let user_line = system_user_line(scope, service_user);
    let sandbox = system_sandbox_lines(scope);
    let read_write = match scope {
        Scope::System => format!("ReadWritePaths={state_dir}\n"),
        Scope::User => String::new(),
    };
    let wanted_by = match scope {
        Scope::System => "multi-user.target",
        Scope::User => "default.target",
    };
    format!(
        "[Unit]
Description=LocAIlity gateway (local model router)
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
{user_line}ExecStart={bin} --state-dir {state_dir}
Environment=\"MALLOC_ARENA_MAX=2\"
EnvironmentFile={env_file}
LimitNOFILE=65536
Restart=on-failure
RestartSec=3
Nice=5
{sandbox}{read_write}
[Install]
WantedBy={wanted_by}
"
    )
}

/// Pure: the full ExecStart argument string for a node unit.
pub(crate) fn node_exec_args(bin: &str, state_dir: &str, opts: &NodeOpts) -> String {
    let mut args = bin.to_string();
    if let Some(sc) = node_subcommand(bin) {
        args.push_str(&format!(" {sc}"));
    }
    args.push_str(&format!(" --host 0.0.0.0 --port {}", opts.port));
    if let Some(host) = opts.advertise_host.as_deref().filter(|h| !h.is_empty()) {
        args.push_str(&format!(" --advertise-host {host}"));
    }
    args.push_str(&format!(
        " --state-dir {state_dir} --token-env {}",
        opts.token_env
    ));
    if opts.allow_downloads {
        args.push_str(" --allow-downloads");
    }
    args
}

/// Pure: render the systemd unit that runs the node worker agent.
pub(crate) fn render_node_systemd_unit(
    bin: &str,
    state_dir: &str,
    scope: Scope,
    service_user: Option<&str>,
    opts: &NodeOpts,
) -> String {
    let env_file = match scope {
        Scope::User => "-%h/.config/locaility/node.env",
        Scope::System => "-/etc/locaility/node.env",
    };
    let user_line = system_user_line(scope, service_user);
    let sandbox = system_sandbox_lines(scope);
    let read_write = match scope {
        Scope::System => format!("ReadWritePaths={state_dir}\n"),
        Scope::User => String::new(),
    };
    let wanted_by = match scope {
        Scope::System => "multi-user.target",
        Scope::User => "default.target",
    };
    let exec_args = node_exec_args(bin, state_dir, opts);
    format!(
        "[Unit]
Description=LocAIlity node (worker agent)
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
{user_line}ExecStart={exec_args}
Environment=\"MALLOC_ARENA_MAX=2\"
EnvironmentFile={env_file}
LimitNOFILE=65536
Restart=always
RestartSec=5
Nice=5
{sandbox}{read_write}
[Install]
WantedBy={wanted_by}
"
    )
}

/// Pure: render the launchd user agent plist that runs the gateway.
pub(crate) fn render_launchd_plist(bin: &str, state_dir: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{bin}</string>
		<string>--state-dir</string>
		<string>{state_dir}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#,
        label = GATEWAY_LAUNCHD_LABEL,
        bin = xml_escape(bin),
        state_dir = xml_escape(state_dir),
        log = xml_escape(&format!("{state_dir}/gateway.log")),
    )
}

/// Pure: render the launchd user agent plist that runs the node worker agent.
pub(crate) fn render_node_launchd_plist(bin: &str, state_dir: &str, opts: &NodeOpts) -> String {
    let mut program_args = String::new();
    program_args.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(bin)));
    if let Some(sc) = node_subcommand(bin) {
        program_args.push_str(&format!("\t\t<string>{sc}</string>\n"));
    }
    program_args.push_str("\t\t<string>--host</string>\n\t\t<string>0.0.0.0</string>\n");
    program_args.push_str(&format!(
        "\t\t<string>--port</string>\n\t\t<string>{}</string>\n",
        opts.port
    ));
    if let Some(host) = opts.advertise_host.as_deref().filter(|h| !h.is_empty()) {
        program_args.push_str(&format!(
            "\t\t<string>--advertise-host</string>\n\t\t<string>{}</string>\n",
            xml_escape(host)
        ));
    }
    program_args.push_str(&format!(
        "\t\t<string>--state-dir</string>\n\t\t<string>{}</string>\n",
        xml_escape(state_dir)
    ));
    program_args.push_str(&format!(
        "\t\t<string>--token-env</string>\n\t\t<string>{}</string>\n",
        xml_escape(&opts.token_env)
    ));
    if opts.allow_downloads {
        program_args.push_str("\t\t<string>--allow-downloads</string>\n");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{program_args}	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#,
        label = NODE_LAUNCHD_LABEL,
        program_args = program_args,
        log = xml_escape(&format!("{state_dir}/node.log")),
    )
}
