// crates/locaility-server/src/runtime/proc.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Backend child process lifecycle: spawn tracking, liveness probes, and
//! graceful stop. Extracted from runtime/mod.rs to keep that file under the
//! 750-line cap; behavior is unchanged.

use std::process::Child;
#[cfg(not(unix))]
use std::process::Command;
use std::sync::{Mutex, OnceLock};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = 9;

/// Process-global registry of spawned backend children. `std::mem::forget`
/// drops the only owner that could `wait()` on a child, so a stopped backend
/// lingers as a `<defunct>` zombie that `kill(pid, 0)` still reports as alive,
/// making `stop_pid()` wait out its full 60s+10s timeout. Tracking every
/// spawned child lets `reap_children()` collect exited ones so `stop_pid()`
/// and `proc_running()` see them gone immediately.
static SPAWNED_CHILDREN: OnceLock<Mutex<Vec<Child>>> = OnceLock::new();

fn spawned_children() -> &'static Mutex<Vec<Child>> {
    SPAWNED_CHILDREN.get_or_init(|| Mutex::new(Vec::new()))
}

/// Reap every tracked child that has already exited so it does not linger as
/// a zombie. Exited children are dropped from the registry; live ones are kept.
fn reap_children() {
    let mut children = spawned_children().lock().unwrap_or_else(|e| e.into_inner());
    children.retain_mut(|c| !matches!(c.try_wait(), Ok(Some(_))));
}

/// Track a freshly spawned backend child so it can be reaped later instead of
/// being forgotten (which would leave a zombie behind).
pub fn track_child(child: Child) {
    reap_children();
    spawned_children()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(child);
}

/// Pure parser for `tasklist /NH /FO CSV` output: the process is alive when a
/// non-empty CSV row lists its pid in the second quoted field. Windows prints
/// `INFO: No tasks...` or nothing at all once the process is gone.
#[cfg(any(windows, test))]
pub(super) fn parse_tasklist_csv_alive(output: &str, pid: i64) -> bool {
    let want = pid.to_string();
    output.lines().any(|line| {
        let line = line.trim();
        if line.is_empty() {
            return false;
        }
        // Rows look like "image.exe","1234","Console","1","100,000 K"; the
        // quote-comma-quote separators keep commas inside fields (memory) intact.
        line.split("\",\"").nth(1).map(str::trim) == Some(want.as_str())
    })
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close_paren) = stat.rfind(')') else {
        return false;
    };
    matches!(
        stat[close_paren + 1..].trim_start().chars().next(),
        Some('Z' | 'X')
    )
}

#[cfg(any(all(unix, not(target_os = "linux")), test))]
pub(super) fn parse_ps_stat_is_zombie(output: &str) -> bool {
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.chars().next())
        .is_some_and(|ch| matches!(ch, 'Z' | 'z' | 'X' | 'x'))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_zombie(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    parse_ps_stat_is_zombie(&String::from_utf8_lossy(&out.stdout))
}

pub fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    // Reap exited tracked children first: on Unix a zombie still answers
    // kill(pid, 0), so without reaping, stop_pid() would wait out its full
    // timeout for a process that is already gone.
    reap_children();
    #[cfg(unix)]
    {
        let alive = unsafe { kill(pid as i32, 0) == 0 };
        alive && !is_zombie(pid)
    }
    #[cfg(not(unix))]
    {
        let Ok(out) = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
        else {
            return false;
        };
        parse_tasklist_csv_alive(&String::from_utf8_lossy(&out.stdout), pid)
    }
}

#[cfg(unix)]
fn pgid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    reap_children();
    unsafe { kill(-(pid as i32), 0) == 0 }
}

/// On macOS XNU, `kill(-pgid, 0)` returns `-1` with `EPERM` (instead of `0` or
/// `ESRCH`) during the brief window where every remaining member of `pgid` has
/// entered `SZOMB` and is waiting for `launchd` to reap it.
#[cfg(unix)]
fn pgid_zombie_reaping(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    reap_children();
    let rc = unsafe { kill(-(pid as i32), 0) };
    rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(super) fn pid_or_pgid_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        pid_alive(pid) || (pgid_alive(pid) && !is_zombie(pid))
    }
    #[cfg(not(unix))]
    {
        pid_alive(pid)
    }
}

/// `pub` so runtime/mod.rs can re-export it for `runtime::stop_pid` callers;
/// the `proc` module itself is private, so this does not widen the API.
pub fn stop_pid(pid: i64) {
    #[cfg(unix)]
    {
        if !pid_alive(pid) && !pgid_alive(pid) {
            return;
        }
        unsafe {
            if kill(-(pid as i32), SIGTERM) != 0 {
                let _ = kill(pid as i32, SIGTERM);
            }
        }
        let term_deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < term_deadline && pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(200));
        }
        // When the group leader exits quickly on SIGTERM, give remaining
        // process-group grandchildren a brief grace window before SIGKILL.
        if !pid_alive(pid) && pgid_alive(pid) && !is_zombie(pid) {
            let grace = std::time::Instant::now() + Duration::from_millis(600);
            while std::time::Instant::now() < grace && pgid_alive(pid) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if pid_alive(pid) || (pgid_alive(pid) && !is_zombie(pid)) {
            unsafe {
                if kill(-(pid as i32), SIGKILL) != 0 {
                    let _ = kill(pid as i32, SIGKILL);
                }
            }
            let kill_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < kill_deadline
                && (pid_alive(pid) || (pgid_alive(pid) && !is_zombie(pid)))
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            let reap_deadline = std::time::Instant::now() + Duration::from_millis(250);
            while std::time::Instant::now() < reap_deadline && pgid_zombie_reaping(pid) {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    #[cfg(not(unix))]
    {
        // Windows: kill the whole process tree (taskkill /T) so a backend's
        // children do not outlive the gateway. A missing pid is not an error.
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
}
