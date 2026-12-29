// gateway/src/service/linger.rs
//! systemd user linger state for the gateway and node user services. A user
//! service only starts at boot when linger is enabled for the user; without it
//! the service waits for an interactive login session.

use super::run_cmd;

/// Result of probing `loginctl show-user <user> -p Linger --value`.
#[derive(Debug, PartialEq, Eq)]
pub enum LingerState {
    /// Linger is enabled: user services run without an active login session.
    Enabled,
    /// Linger is disabled: user services only run while the user is logged in.
    Disabled,
    /// loginctl is unavailable or returned an unexpected value.
    Unavailable(String),
}

/// Pure: classify the exit code and stdout of a `loginctl show-user` probe.
pub fn parse_linger_output(code: i32, out: &str) -> LingerState {
    if code != 0 {
        return LingerState::Unavailable(out.trim().to_string());
    }
    match out.trim() {
        "yes" => LingerState::Enabled,
        "no" => LingerState::Disabled,
        other => LingerState::Unavailable(other.to_string()),
    }
}

/// Probe the linger state of `user` (None = the invoking user) via loginctl.
pub fn check_linger(user: Option<&str>) -> LingerState {
    let mut args: Vec<&str> = vec!["show-user"];
    if let Some(u) = user {
        args.push(u);
    }
    args.extend(["-p", "Linger", "--value"]);
    let (code, out) = run_cmd("loginctl", &args);
    parse_linger_output(code, &out)
}

/// Enable linger for `user` (None = the invoking user). Returns the captured
/// output so callers can surface a failure reason.
pub fn enable_linger(user: Option<&str>) -> (i32, String) {
    let mut args: Vec<&str> = vec!["enable-linger"];
    if let Some(u) = user {
        args.push(u);
    }
    run_cmd("loginctl", &args)
}
