// crates/xtask/src/playwright.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust isolated gateway launcher, SQLite forensics seeder, and Playwright
//! E2E test runner (`cargo xtask playwright [--bin PATH]`).

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

struct PlaywrightGuard {
    work: PathBuf,
    open_child: Option<Child>,
    auth_child: Option<Child>,
}

impl Drop for PlaywrightGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.open_child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(mut c) = self.auth_child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = fs::remove_dir_all(&self.work);
    }
}

fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    Ok(listener.local_addr().map_err(|e| e.to_string())?.port())
}

fn resolve_gateway_bin(root: &Path, explicit: Option<&Path>) -> Result<PathBuf, (i32, String)> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err((
            1,
            format!(
                "playwright: ERROR: gateway binary not found at {}",
                p.display()
            ),
        ));
    }
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));

    let mut candidates = vec![
        target_dir
            .join("release")
            .join(format!("locaility-gateway{ext}")),
        target_dir
            .join("debug")
            .join(format!("locaility-gateway{ext}")),
        root.join("gateway/target/release")
            .join(format!("locaility-gateway{ext}")),
        root.join("gateway/target/debug")
            .join(format!("locaility-gateway{ext}")),
    ];
    candidates.retain(|p| p.is_file());
    candidates.sort_by_key(|p| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH)
    });
    candidates.pop().ok_or_else(|| {
        (
            1,
            "playwright: ERROR: locaility-gateway binary not found; build gateway first or pass --bin".into(),
        )
    })
}

fn wait_health(port: u16, label: &str, log_path: &Path) -> Result<(), (i32, String)> {
    for _ in 0..100 {
        if let Ok(mut stream) = TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_millis(250),
        ) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let req = format!(
                "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok() {
                let mut resp = String::new();
                let _ = stream.read_to_string(&mut resp);
                if resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200") {
                    return Ok(());
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    let log_body = fs::read_to_string(log_path).unwrap_or_default();
    Err((
        1,
        format!(
            "playwright: ERROR: {label} gateway on port {port} did not become healthy\n{log_body}"
        ),
    ))
}

pub fn run_playwright(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut bin_opt: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bin" => {
                bin_opt = Some(PathBuf::from(crate::git::take_flag_val(
                    "playwright",
                    args,
                    i,
                    "--bin",
                )?));
                i += 2;
            }
            "-h" | "--help" => {
                println!("usage: cargo xtask playwright [--bin PATH]");
                return Ok(());
            }
            other => {
                return Err((2, format!("playwright: unknown option: {other}")));
            }
        }
    }

    let bin = resolve_gateway_bin(root, bin_opt.as_deref())?;
    for cmd in ["node", "sqlite3"] {
        if Command::new(cmd)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return Err((
                2,
                format!("playwright: ERROR: missing required command '{cmd}'"),
            ));
        }
    }

    let open_port = free_port().map_err(|e| (1, e))?;
    let mut auth_port = free_port().map_err(|e| (1, e))?;
    while auth_port == open_port {
        auth_port = free_port().map_err(|e| (1, e))?;
    }

    let work = std::env::temp_dir().join(format!("locaility-playwright-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    let open_state = work.join("open/state");
    let auth_state = work.join("auth/state");
    fs::create_dir_all(&open_state).map_err(|e| (1, e.to_string()))?;
    fs::create_dir_all(&auth_state).map_err(|e| (1, e.to_string()))?;

    let mut guard = PlaywrightGuard {
        work: work.clone(),
        open_child: None,
        auth_child: None,
    };

    let token = "ci-dashboard-test-token-0123456789";
    let open_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "port": open_port, "idle_timeout_s": 900 },
        "monitor": { "enabled": true },
        "energy": { "enabled": true },
        "slots": [
            { "name": "slot1", "role": "general", "memory_gib": 16, "max_concurrency": 1, "tensor_parallel_size": 1 },
            { "name": "slot2", "role": "small", "memory_gib": 8, "max_concurrency": 1, "tensor_parallel_size": 1 }
        ],
        "models": {}
    });
    let auth_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1",
            "port": auth_port,
            "admin_token_env": "LOCAILITY_ADMIN_TOKEN",
            "idle_timeout_s": 900
        },
        "slots": [
            { "name": "slot1", "role": "general", "memory_gib": 16, "max_concurrency": 1, "tensor_parallel_size": 1 }
        ],
        "models": {}
    });

    let open_cfg_path = open_state.join("config.json");
    let auth_cfg_path = auth_state.join("config.json");
    fs::write(
        &open_cfg_path,
        serde_json::to_vec_pretty(&open_cfg).unwrap(),
    )
    .map_err(|e| (1, e.to_string()))?;
    fs::write(
        &auth_cfg_path,
        serde_json::to_vec_pretty(&auth_cfg).unwrap(),
    )
    .map_err(|e| (1, e.to_string()))?;

    let open_log = work.join("open/gateway.log");
    let auth_log = work.join("auth/gateway.log");
    let open_log_f = fs::File::create(&open_log).map_err(|e| (1, e.to_string()))?;
    let auth_log_f = fs::File::create(&auth_log).map_err(|e| (1, e.to_string()))?;

    guard.open_child = Some(
        Command::new(&bin)
            .args(["--config"])
            .arg(&open_cfg_path)
            .arg("--state-dir")
            .arg(&open_state)
            .env_remove("LOCAILITY_ADMIN_TOKEN")
            .env("LOCAILITY_STATE", &open_state)
            .stdout(open_log_f.try_clone().map_err(|e| (1, e.to_string()))?)
            .stderr(open_log_f)
            .spawn()
            .map_err(|e| (1, format!("playwright: failed to spawn open gateway: {e}")))?,
    );

    guard.auth_child = Some(
        Command::new(&bin)
            .args(["--config"])
            .arg(&auth_cfg_path)
            .arg("--state-dir")
            .arg(&auth_state)
            .env("LOCAILITY_ADMIN_TOKEN", token)
            .env("LOCAILITY_STATE", &auth_state)
            .stdout(auth_log_f.try_clone().map_err(|e| (1, e.to_string()))?)
            .stderr(auth_log_f)
            .spawn()
            .map_err(|e| (1, format!("playwright: failed to spawn auth gateway: {e}")))?,
    );

    wait_health(open_port, "open", &open_log)?;
    wait_health(auth_port, "auth", &auth_log)?;

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000);
    let (t1, t2, t3) = (now_s - 60, now_s - 30, now_s - 10);
    let seed_sql = format!(
        "INSERT OR IGNORE INTO monitor_samples \
          (ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json) \
         VALUES \
          ({t1}, 5, 22.5, 64.0, 24.0, 40.0, 8.0, 0.2, 24.0, 12.0, 45.0, 140.0, '[{{\"pid\":101,\"name\":\"demo\",\"rss_mib\":512}}]'), \
          ({t2}, 5, 35.0, 64.0, 28.0, 36.0, 8.0, 0.2, 24.0, 14.0, 60.0, 165.0, '[{{\"pid\":101,\"name\":\"demo\",\"rss_mib\":640}}]'); \
         INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary) \
         VALUES ({t2}, 'oom_kill', 'demo-worker', 4242, 'dmesg', 'Out of memory: Killed process 4242 (demo-worker)'); \
         INSERT OR IGNORE INTO energy_samples \
          (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s, gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh) \
         VALUES \
          ({t1}, 140.0, 35.0, 175.0, 0.0, 175.0, 10.0, 0.38, 0.09, 0.0, 1, NULL, 0.0), \
          ({t3}, 160.0, 40.0, 200.0, 0.0, 200.0, 10.0, 0.44, 0.11, 0.0, 1, NULL, 0.0);"
    );

    let mut sqlite = Command::new("sqlite3")
        .arg(open_state.join("locaility.db"))
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| (1, format!("playwright: failed to run sqlite3: {e}")))?;
    if let Some(mut stdin) = sqlite.stdin.take() {
        stdin
            .write_all(seed_sql.as_bytes())
            .map_err(|e| (1, e.to_string()))?;
    }
    let sq_status = sqlite.wait().map_err(|e| (1, e.to_string()))?;
    if !sq_status.success() {
        return Err((1, "playwright: sqlite3 seeding failed".into()));
    }

    let script = if root
        .join("dashboard/e2e/dashboard_playwright.mjs")
        .is_file()
    {
        root.join("dashboard/e2e/dashboard_playwright.mjs")
    } else {
        root.join("tests/dashboard_playwright.mjs")
    };

    let status = Command::new("node")
        .arg(&script)
        .args([
            "--url",
            &format!("http://127.0.0.1:{open_port}/dashboard"),
            "--auth-url",
            &format!("http://127.0.0.1:{auth_port}/dashboard"),
            "--token",
            token,
        ])
        .current_dir(root)
        .status()
        .map_err(|e| (1, format!("playwright: failed to launch node: {e}")))?;
    if !status.success() {
        return Err((status.code().unwrap_or(1), String::new()));
    }
    Ok(())
}
