// crates/locaility-cli/tests/common/procs.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::http::parse_response;
use super::{free_port, TempDir};

/// Running `locaility-gateway` subprocess.
pub struct GatewayProc {
    pub port: u16,
    pub base_url: String,
    pub state_dir: PathBuf,
    pub config_path: PathBuf,
    child: Child,
    log_path: PathBuf,
    _tmp: TempDir,
}

impl GatewayProc {
    pub async fn start(tag: &str, mut config: Value, extra_env: &[(&str, &str)]) -> Self {
        let tmp = TempDir::new(tag);
        let state_dir = tmp.path.join("state");
        fs::create_dir_all(&state_dir).expect("create state dir");
        let config_path = tmp.path.join("config.json");
        let log_path = tmp.path.join("gateway.log");

        for attempt in 1..=3 {
            let port = free_port();
            let gw = config
                .as_object_mut()
                .expect("config object")
                .entry("gateway")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .expect("gateway object");
            gw.entry("host").or_insert_with(|| json!("127.0.0.1"));
            gw.insert("port".into(), json!(port));

            fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap())
                .expect("write config");

            let out_file = fs::File::create(&log_path).expect("create log file");
            let err_file = out_file.try_clone().expect("clone log file");

            let mut cmd = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"));
            cmd.args(["--config"])
                .arg(&config_path)
                .args(["--state-dir"])
                .arg(&state_dir)
                .env("LOCAILITY_STATE", &state_dir)
                .env_remove("LOCAILITY_ADMIN_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::from(out_file))
                .stderr(Stdio::from(err_file));
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().expect("spawn locaility-gateway");
            match try_wait_port_healthy(port, &mut child, &log_path).await {
                Ok(()) => {
                    return Self {
                        port,
                        base_url: format!("http://127.0.0.1:{port}"),
                        state_dir,
                        config_path,
                        child,
                        log_path,
                        _tmp: tmp,
                    };
                }
                Err((msg, addr_in_use)) if (addr_in_use || cfg!(windows)) && attempt < 3 => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = msg;
                }
                Err((msg, _)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{msg}");
                }
            }
        }
        unreachable!("retry loop returns or panics")
    }

    pub fn write_config(&self, config: &Value) {
        fs::write(
            &self.config_path,
            serde_json::to_vec_pretty(config).unwrap(),
        )
        .expect("rewrite config");
    }
}

impl Drop for GatewayProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Running `locaility-gateway node` subprocess.
pub struct NodeProc {
    pub port: u16,
    pub base_url: String,
    pub state_dir: PathBuf,
    child: Child,
    log_path: PathBuf,
    _tmp: TempDir,
}

impl NodeProc {
    pub async fn start(
        tag: &str,
        config: Value,
        extra_env: &[(&str, &str)],
        extra_args: &[&str],
    ) -> Self {
        let tmp = TempDir::new(tag);
        let state_dir = tmp.path.join("state");
        fs::create_dir_all(&state_dir).expect("create node state dir");
        let config_path = tmp.path.join("config.json");
        fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap())
            .expect("write node config");
        let log_path = tmp.path.join("node.log");

        for attempt in 1..=3 {
            let port = free_port();
            let out_file = fs::File::create(&log_path).expect("create node log");
            let err_file = out_file.try_clone().expect("clone node log");

            let mut cmd = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"));
            cmd.args(["node", "--host", "127.0.0.1", "--port", &port.to_string()])
                .arg("--config")
                .arg(&config_path)
                .arg("--state-dir")
                .arg(&state_dir)
                .args(extra_args)
                .env("LOCAILITY_STATE", &state_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::from(out_file))
                .stderr(Stdio::from(err_file));
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().expect("spawn locaility-gateway node");
            match try_wait_port_healthy(port, &mut child, &log_path).await {
                Ok(()) => {
                    return Self {
                        port,
                        base_url: format!("http://127.0.0.1:{port}"),
                        state_dir,
                        child,
                        log_path,
                        _tmp: tmp,
                    };
                }
                Err((msg, addr_in_use)) if (addr_in_use || cfg!(windows)) && attempt < 3 => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = msg;
                }
                Err((msg, _)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{msg}");
                }
            }
        }
        unreachable!("retry loop returns or panics")
    }
}

impl Drop for NodeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn try_wait_port_healthy(
    port: u16,
    child: &mut Child,
    log_path: &PathBuf,
) -> Result<(), (String, bool)> {
    let start = Instant::now();
    let mut last = String::from("no response");
    let limit = if cfg!(windows) {
        Duration::from_secs(45)
    } else {
        Duration::from_secs(20)
    };
    while start.elapsed() < limit {
        if let Ok(Some(status)) = child.try_wait() {
            let log = fs::read_to_string(log_path).unwrap_or_default();
            let addr_in_use = log.contains("Address already in use")
                || log.contains("os error 48")
                || log.contains("os error 98")
                || log.contains("os error 10048");
            return Err((
                format!("process for 127.0.0.1:{port} exited early with {status}\nlog:\n{log}"),
                addr_in_use,
            ));
        }
        if let Ok(Ok(mut s)) = tokio::time::timeout(
            Duration::from_millis(250),
            TcpStream::connect(format!("127.0.0.1:{port}")),
        )
        .await
        {
            let req = format!(
                "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if s.write_all(req.as_bytes()).await.is_ok() {
                let mut buf = Vec::new();
                if s.read_to_end(&mut buf).await.is_ok() {
                    let resp = parse_response(&buf);
                    if resp.status == 200 || resp.status == 401 {
                        return Ok(());
                    }
                    last = format!("HTTP {}", resp.status);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = fs::read_to_string(log_path).unwrap_or_default();
    Err((
        format!(
            "process on 127.0.0.1:{port} not healthy within {}s (last: {last})\nlog:\n{log}",
            limit.as_secs()
        ),
        false,
    ))
}
