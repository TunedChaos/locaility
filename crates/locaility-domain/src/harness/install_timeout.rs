// crates/locaility-domain/src/harness/install_timeout.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded execution and process-tree watchdog helpers for CLI and PTY harness
//! installers so hung network downloads or unexpected TTY reads fail cleanly.

use std::ffi::OsString;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Default maximum installer runtime (15 minutes) when `LOCAILITY_INSTALL_TIMEOUT_SECS` is unset.
pub const DEFAULT_INSTALL_TIMEOUT_SECS: u64 = 900;

const MIN_TIMEOUT_SECS: u64 = 5;
const MAX_TIMEOUT_SECS: u64 = 3600;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Reads optional `LOCAILITY_INSTALL_TIMEOUT_SECS`, clamped to `5..=3600` seconds.
pub fn effective_install_timeout() -> Duration {
    let secs = std::env::var("LOCAILITY_INSTALL_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_INSTALL_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// Human-readable timeout string preserving sub-second precision in unit tests.
pub fn format_timeout_duration(timeout: Duration) -> String {
    if timeout.as_secs() > 0 && timeout.subsec_nanos() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{:.2}s", timeout.as_secs_f64())
    }
}

/// Spawns a background watchdog thread invoking `poll_last_activity`:
/// - `None` indicates the session is no longer active (watchdog exits).
/// - `Some(last_activity)` keeps polling until inactivity exceeds `timeout` or
///   wall-clock time exceeds `3 * timeout`, then invokes `on_timeout()` once.
pub fn spawn_session_watchdog<P, T>(
    thread_name: String,
    timeout: Duration,
    mut poll_last_activity: P,
    on_timeout: T,
) where
    P: FnMut() -> Option<Instant> + Send + 'static,
    T: FnOnce() -> Option<u32> + Send + 'static,
{
    if timeout.is_zero() {
        return;
    }
    let started_at = Instant::now();
    let hard_ceiling = timeout.saturating_mul(3);
    let tick = timeout
        .min(Duration::from_millis(50))
        .max(Duration::from_millis(10));
    let _ = thread::Builder::new()
        .name(thread_name)
        .spawn(move || loop {
            thread::sleep(tick);
            let Some(last_activity) = poll_last_activity() else {
                return;
            };
            let now = Instant::now();
            if now.saturating_duration_since(last_activity) < timeout
                && now.saturating_duration_since(started_at) < hard_ceiling
            {
                continue;
            }
            if let Some(pid) = on_timeout() {
                kill_process_tree(pid);
            }
            return;
        });
}

/// Terminates `pid` and its entire Unix process group (`setsid` leader).
#[cfg(unix)]
pub fn kill_process_tree(pid: u32) {
    // SAFETY: sends SIGKILL to the child process group created by setsid() and the leader PID.
    unsafe {
        let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        let _ = libc::kill(pid as i32, libc::SIGKILL);
    }
}

/// Terminates `pid` and its descendants on Windows via `taskkill /F /T`.
#[cfg(not(unix))]
pub fn kill_process_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn spawn_pipe_reader<R>(mut reader: R) -> Receiver<String>
where
    R: Read + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut collected = String::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => collected.push_str(&String::from_utf8_lossy(&buf[..n])),
            }
        }
        let _ = tx.send(collected);
    });
    rx
}

/// Runs `cmd` through the host shell with `PATH` set to `augmented_path`,
/// enforcing `timeout` and draining stdout/stderr concurrently so 64 KiB pipe
/// buffers never deadlock.
pub fn run_cmd_with_augmented_path_timeout(
    cmd: &str,
    augmented_path: OsString,
    timeout: Duration,
) -> Result<(), String> {
    #[cfg(unix)]
    let mut command = {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        // SAFETY: setsid creates a dedicated session/process group in the forked child before exec.
        unsafe {
            c.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
        c
    };
    #[cfg(not(unix))]
    let mut command = {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd]);
        c
    };

    let mut child = command
        .env("PATH", &augmented_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run prerequisite command: {e}"))?;

    let stdout_rx = child
        .stdout
        .take()
        .ok_or_else(|| "installer stdout pipe unavailable".to_string())
        .map(spawn_pipe_reader)?;
    let stderr_rx = child
        .stderr
        .take()
        .ok_or_else(|| "installer stderr pipe unavailable".to_string())
        .map(spawn_pipe_reader)?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "installer timed out after {}: {cmd}",
                        format_timeout_duration(timeout)
                    ));
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(e) => return Err(format!("cannot poll prerequisite command: {e}")),
        }
    };

    let stderr = stderr_rx.recv_timeout(DRAIN_GRACE).unwrap_or_default();
    let stdout = stdout_rx.recv_timeout(DRAIN_GRACE).unwrap_or_default();
    if !status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(format!("command failed ({status}): {detail}"));
    }
    Ok(())
}
