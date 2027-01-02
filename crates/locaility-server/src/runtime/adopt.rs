// crates/locaility-server/src/runtime/adopt.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Adopt a llama.cpp router that is already listening on the backend port
//! but is not recorded in server.json (for example after its state file was
//! removed while the process kept running). Without this, every load tries
//! to start a second router and fails with "port is in use".

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::proc::pid_alive;
use super::NativeRuntime;

/// PIDs that own a listening TCP socket on `port` (Linux only; empty elsewhere).
#[cfg(target_os = "linux")]
pub(super) fn listener_pids(port: u16) -> Vec<i64> {
    let mut inodes = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 || cols[3] != "0A" {
                continue;
            }
            let Some(hex_port) = cols[1].rsplit(':').next() else {
                continue;
            };
            if u16::from_str_radix(hex_port, 16).ok() == Some(port) {
                inodes.push(cols[9].to_string());
            }
        }
    }
    let mut pids = Vec::new();
    if inodes.is_empty() {
        return pids;
    }
    let Ok(procs) = fs::read_dir("/proc") else {
        return pids;
    };
    for entry in procs.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                let t = target.to_string_lossy();
                if let Some(inode) = t.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']')) {
                    if inodes.iter().any(|i| i == inode) && !pids.contains(&pid) {
                        pids.push(pid);
                    }
                }
            }
        }
    }
    pids
}

#[cfg(not(target_os = "linux"))]
pub(super) fn listener_pids(_port: u16) -> Vec<i64> {
    Vec::new()
}

fn cmdline(pid: i64) -> String {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default()
}

impl NativeRuntime {
    /// If a llama.cpp router that belongs to this state directory is already
    /// listening on the backend port, record it in server.json and return true.
    pub(super) async fn adopt_running_router(&self, port: u16) -> bool {
        if self.cfg.runtime != "llamacpp" {
            return false;
        }
        let state = self.state_dir.to_string_lossy().to_string();
        let owner = listener_pids(port).into_iter().find(|pid| {
            let cmd = cmdline(*pid);
            pid_alive(*pid) && cmd.contains("llama-server") && cmd.contains(&state)
        });
        let Some(pid) = owner else {
            return false;
        };
        let url = format!("http://{}:{port}/models", self.cfg.host);
        if !matches!(
            crate::http_client::get_json(&url, &[], 3.0).await,
            Ok((200..=299, _))
        ) {
            return false;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let body = json!({"pid": pid, "port": port, "started": now, "adopted": true});
        let path = self.state_dir.join("server.json");
        if fs::write(
            &path,
            serde_json::to_string_pretty(&body).unwrap_or_default(),
        )
        .is_err()
        {
            return false;
        }
        eprintln!(
            "locaility: adopted the llama-server already listening on port {port} (pid {pid}); recorded it in server.json"
        );
        true
    }

    /// Stop an untracked llama.cpp router on the backend port, if any.
    pub(super) fn stop_untracked_router(&self) {
        if self.cfg.runtime != "llamacpp" || self.state_dir.join("server.json").exists() {
            return;
        }
        let state = self.state_dir.to_string_lossy().to_string();
        for pid in listener_pids(self.cfg.backend_port) {
            let cmd = cmdline(pid);
            if cmd.contains("llama-server") && cmd.contains(&state) {
                eprintln!("locaility: stopping untracked llama-server pid {pid}");
                super::proc::stop_pid(pid);
            }
        }
    }
}
