// crates/locaility-domain/src/service/linger.rs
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

fn resolve_linger_user(user: Option<&str>) -> Option<String> {
    if let Some(u) = user.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(u.to_string());
    }
    if let Some(u) = std::env::var("USER").ok().filter(|s| !s.trim().is_empty()) {
        return Some(u.trim().to_string());
    }
    let (code, out) = run_cmd("id", &["-un"]);
    (code == 0 && !out.trim().is_empty()).then(|| out.trim().to_string())
}

pub fn check_linger(user: Option<&str>) -> LingerState {
    let Some(u) = resolve_linger_user(user) else {
        return LingerState::Unavailable("cannot determine current username".to_string());
    };
    let (code, out) = run_cmd("loginctl", &["show-user", &u, "-p", "Linger", "--value"]);
    parse_linger_output(code, &out)
}

pub fn enable_linger(user: Option<&str>) -> (i32, String) {
    let u = resolve_linger_user(user);
    let args: Vec<&str> = u
        .as_deref()
        .map_or(vec!["enable-linger"], |n| vec!["enable-linger", n]);
    run_cmd("loginctl", &args)
}
