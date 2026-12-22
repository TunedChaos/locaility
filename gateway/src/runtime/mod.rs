// gateway/src/runtime/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust backend process manager for llamacpp, vllm, sglang, and mlx.
//! Replaces python3 -m locaility.runtime_hook on the hot path with zero Python
//! subprocesses; LOCAILITY_RUNTIME_HOOK still overrides when explicitly set.

pub(crate) mod builders;
mod cpu_slot;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::Config;
use crate::http_client;

pub use builders::{
    expand_home, hf_hub_dir, is_downloaded, llamacpp_argv, llamacpp_cpu_argv, llamacpp_cpu_env,
    llamacpp_gpu_env, mlx_argv, render_models_ini, render_slot_models_ini, sglang_argv,
    slot_gpu_env, slots_or_default, vllm_argv,
};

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
fn track_child(child: Child) {
    reap_children();
    spawned_children()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(child);
}

#[derive(Debug, Clone)]
pub struct RuntimeTarget {
    pub url: String,
    pub api_model: Option<String>,
}

pub fn which(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if bin.contains(std::path::MAIN_SEPARATOR) || bin.contains('/') {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn port_free(host: &str, port: u16) -> bool {
    TcpListener::bind((host, port)).is_ok()
}

/// Pure parser for `tasklist /NH /FO CSV` output: the process is alive when a
/// non-empty CSV row lists its pid in the second quoted field. Windows prints
/// `INFO: No tasks...` or nothing at all once the process is gone.
#[cfg(any(windows, test))]
pub fn parse_tasklist_csv_alive(output: &str, pid: i64) -> bool {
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
        unsafe { kill(pid as i32, 0) == 0 }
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

pub fn stop_pid(pid: i64) {
    #[cfg(unix)]
    {
        if !pid_alive(pid) {
            return;
        }
        for (sig, wait_secs) in [(SIGTERM, 60_u64), (SIGKILL, 10_u64)] {
            unsafe {
                if kill(-(pid as i32), sig) != 0 {
                    let _ = kill(pid as i32, sig);
                }
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(wait_secs);
            while std::time::Instant::now() < deadline && pid_alive(pid) {
                std::thread::sleep(Duration::from_millis(500));
            }
            if !pid_alive(pid) {
                break;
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

pub struct NativeRuntime {
    pub cfg: Config,
    pub state_dir: PathBuf,
}

impl NativeRuntime {
    pub fn new(cfg: Config, state_dir: PathBuf) -> Self {
        Self { cfg, state_dir }
    }

    fn proc_state(&self, key: &str) -> Value {
        let p = self.state_dir.join(format!("{key}.json"));
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    fn proc_running(&self, key: &str) -> bool {
        self.proc_state(key)
            .get("pid")
            .and_then(Value::as_i64)
            .is_some_and(pid_alive)
    }

    fn proc_port(&self, key: &str) -> Option<u16> {
        self.proc_state(key)
            .get("port")
            .and_then(Value::as_u64)
            .map(|p| p as u16)
    }

    fn stop_proc(&self, key: &str) {
        if let Some(pid) = self.proc_state(key).get("pid").and_then(Value::as_i64) {
            stop_pid(pid);
        }
        let _ = fs::remove_file(self.state_dir.join(format!("{key}.json")));
    }

    async fn spawn_proc(
        &self,
        key: &str,
        argv: Vec<String>,
        port: u16,
        health_path: &str,
        extra: Value,
        env_extra: Vec<(String, String)>,
    ) -> Result<(), String> {
        let default_timeout = if key == "server" { 60.0 } else { 900.0 };
        let Some((prog, rest)) = argv.split_first() else {
            return Err("empty server argv".to_string());
        };
        if which(prog).is_none() {
            return Err(format!(
                "'{prog}' not found on PATH; install the runtime for this profile (see profiles/)"
            ));
        }
        if !port_free(&self.cfg.host, port) {
            return Err(format!(
                "port {port} is in use; change backend_port in config.json"
            ));
        }
        fs::create_dir_all(&self.state_dir).map_err(|e| e.to_string())?;
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join(format!("{key}.log")))
            .map_err(|e| format!("cannot open log file: {e}"))?;
        let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

        let mut cmd = if which("nice").is_some() {
            let mut c = Command::new("nice");
            c.arg("-n")
                .arg(self.cfg.nice.unwrap_or(10).to_string())
                .arg(prog)
                .args(rest);
            c
        } else {
            let mut c = Command::new(prog);
            c.args(rest);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));
        if let Some(t) = self.cfg.threads {
            if std::env::var_os("OMP_NUM_THREADS").is_none() {
                cmd.env("OMP_NUM_THREADS", t.to_string());
            }
        }
        for (k, v) in env_extra {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn {prog}: {e}"))?;
        let pid = child.id() as i64;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut st = serde_json::Map::new();
        st.insert("pid".into(), json!(pid));
        st.insert("port".into(), json!(port));
        st.insert("started".into(), json!(now));
        if let Value::Object(map) = extra {
            for (k, v) in map {
                st.insert(k, v);
            }
        }
        let state_path = self.state_dir.join(format!("{key}.json"));
        let tmp = self.state_dir.join(format!(".{key}.json.tmp"));
        fs::write(
            &tmp,
            serde_json::to_string_pretty(&Value::Object(st)).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
        fs::rename(&tmp, &state_path).map_err(|e| e.to_string())?;

        let timeout = self.cfg.start_timeout.unwrap_or(default_timeout);
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout.max(1.0));
        let health_url = format!("http://{}:{}{}", self.cfg.host, port, health_path);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                let _ = fs::remove_file(&state_path);
                return Err(format!(
                    "server exited early; see {}",
                    self.state_dir.join(format!("{key}.log")).display()
                ));
            }
            if matches!(
                http_client::get_json(&health_url, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                track_child(child);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(&state_path);
        Err(format!(
            "server did not become healthy in time; see {}",
            self.state_dir.join(format!("{key}.log")).display()
        ))
    }

    pub fn base_url(&self) -> String {
        if self.cfg.runtime == "llamacpp" {
            let port = self.proc_port("server").unwrap_or(self.cfg.backend_port);
            return format!("http://{}:{port}", self.cfg.host);
        }
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(p) = self.proc_port(&key) {
                    return format!("http://{}:{p}", self.cfg.host);
                }
            }
        }
        format!("http://{}:{}", self.cfg.host, self.cfg.backend_port)
    }

    pub fn running(&self) -> bool {
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_running();
        }
        slots_or_default(&self.cfg)
            .iter()
            .any(|s| self.proc_running(&format!("server-{}", s.name)))
    }

    pub async fn healthy(&self) -> bool {
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_healthy().await;
        }
        let mut live = Vec::new();
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(p) = self.proc_port(&key) {
                    live.push(format!("http://{}:{p}/v1/models", self.cfg.host));
                }
            }
        }
        if live.is_empty() {
            return false;
        }
        for url in live {
            if !matches!(
                http_client::get_json(&url, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                return false;
            }
        }
        true
    }

    pub fn api_model(&self, name: &str) -> String {
        if self.cfg.runtime == "mlx" {
            return self
                .cfg
                .models
                .get(name)
                .and_then(|m| m.source.clone())
                .unwrap_or_else(|| name.to_string());
        }
        name.to_string()
    }

    async fn llamacpp_statuses(&self) -> BTreeMap<String, String> {
        if !self.proc_running("server") {
            return BTreeMap::new();
        }
        self.statuses_from(&self.base_url()).await
    }

    pub async fn assignments(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_assignments().await;
        }
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(m) = self.proc_state(&key).get("model").and_then(Value::as_str) {
                    out.insert(s.name, m.to_string());
                }
            }
        }
        out
    }

    async fn up_llamacpp(&self) -> Result<(), String> {
        if self.proc_running("server") && self.healthy().await {
            return Ok(());
        }
        self.stop_proc("server");
        fs::create_dir_all(&self.state_dir).map_err(|e| e.to_string())?;
        let ini_path = self.state_dir.join("models.ini");
        fs::write(&ini_path, render_models_ini(&self.cfg)).map_err(|e| e.to_string())?;
        let argv = llamacpp_argv(&self.cfg, &ini_path);
        let mut argv = argv;
        let reserved = crate::resources::load(&self.state_dir).cpu_threads;
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0);
        if !crate::resources::threads_set(&self.cfg.server_args) {
            if let Some(t) = crate::resources::thread_limit(cpus, reserved) {
                argv.push("--threads".to_string());
                argv.push(t.to_string());
            }
        }
        let env_extra = llamacpp_gpu_env(&self.cfg);
        self.spawn_proc(
            "server",
            argv,
            self.cfg.backend_port,
            "/models",
            json!({}),
            env_extra,
        )
        .await
    }

    pub async fn up(&self) -> Result<(), String> {
        if self.cfg.runtime != "llamacpp" {
            if self.running() {
                return Ok(());
            }
            let Some(default) = self.cfg.default_model.as_deref() else {
                return Err(
                    "this runtime serves one model per process; run: llm-use load NAME".into(),
                );
            };
            let slot = slots_or_default(&self.cfg)[0].name.clone();
            self.load_slot(default, &slot, false).await?;
            return Ok(());
        }
        self.up_llamacpp().await
    }

    pub fn down(&self) {
        if self.cfg.runtime == "llamacpp" {
            self.stop_proc("server");
            // Issue #27: also stop every dedicated CPU slot server.
            for s in slots_or_default(&self.cfg) {
                if crate::device::explicit_cpu(&s) {
                    self.stop_proc(&format!("server-{}", s.name));
                }
            }
        } else {
            for s in slots_or_default(&self.cfg) {
                self.stop_proc(&format!("server-{}", s.name));
            }
        }
        let _ = fs::write(self.state_dir.join("slots.json"), "{}\n");
    }

    pub async fn load_slot(
        &self,
        model_name: &str,
        slot_name: &str,
        allow_download: bool,
    ) -> Result<RuntimeTarget, String> {
        let model = self
            .cfg
            .models
            .get(model_name)
            .ok_or_else(|| format!("unknown model '{model_name}' (see: llm-use list)"))?;
        if !allow_download && !is_downloaded(model) {
            let size = model
                .size_gib
                .map(|s| format!(" (about {s} GiB)"))
                .unwrap_or_default();
            return Err(format!(
                "'{model_name}' is not downloaded yet{size}. Ask the user first, check free disk, \
                 then re-run with --allow-download (one download at a time)."
            ));
        }

        // Issue #27: a slot explicitly pinned to the CPU (`device: "cpu"`)
        // runs on its own llama-server process and only enforces the RAM
        // reserve; every other slot stays on the shared GPU router. The
        // reserve gate queues per device, so CPU loads never wait behind GPU
        // VRAM waiters. `queue_timeout_s` is the default bound;
        // `resources.load_queue_timeout_s` overrides it.
        let found = slots_or_default(&self.cfg)
            .into_iter()
            .enumerate()
            .find(|(_, s)| s.name == slot_name);
        let cpu = found
            .as_ref()
            .is_some_and(|(_, s)| crate::device::explicit_cpu(s));
        let gate_device = found
            .as_ref()
            .map(|(_, s)| crate::device::effective_device(s, &crate::hardware::cached_profile()))
            .unwrap_or("gpu");
        crate::reserve_gate::acquire_for(
            &self.state_dir,
            model_name,
            model.size_gib,
            self.cfg.gateway.queue_timeout_s,
            gate_device,
        )
        .await?;

        if self.cfg.runtime == "llamacpp" {
            if cpu {
                let idx = found.as_ref().map_or(0, |(i, _)| *i);
                return self.load_cpu_slot(model_name, slot_name, idx).await;
            }
            self.up_llamacpp().await?;
            let st = self.llamacpp_statuses().await;
            if st.get(model_name).map(String::as_str) == Some("loaded") {
                return Ok(RuntimeTarget {
                    url: self.base_url(),
                    api_model: Some(self.api_model(model_name)),
                });
            }
            if !st.contains_key(model_name) {
                let any_loaded = st
                    .values()
                    .any(|v| matches!(v.as_str(), "loaded" | "loading" | "sleeping"));
                if any_loaded {
                    return Err(format!(
                        "'{model_name}' is new since the router started; unload other models first"
                    ));
                }
                self.stop_proc("server");
                self.up_llamacpp().await?;
            }
            self.wait_llamacpp_loaded(&self.base_url(), model_name, "server")
                .await?;
            return Ok(RuntimeTarget {
                url: self.base_url(),
                api_model: Some(self.api_model(model_name)),
            });
        }

        let Some((idx, slot)) = found else {
            return Err(format!("unknown slot '{slot_name}'"));
        };
        let key = format!("server-{slot_name}");
        if self.proc_running(&key)
            && self.proc_state(&key).get("model").and_then(Value::as_str) == Some(model_name)
        {
            if let Some(p) = self.proc_port(&key) {
                let u = format!("http://{}:{p}/v1/models", self.cfg.host);
                if matches!(
                    http_client::get_json(&u, &[], 3.0).await,
                    Ok((200..=299, _))
                ) {
                    return Ok(RuntimeTarget {
                        url: format!("http://{}:{p}", self.cfg.host),
                        api_model: Some(self.api_model(model_name)),
                    });
                }
            }
        }
        self.stop_proc(&key);
        let port = self.cfg.backend_port + idx as u16;
        let argv = match self.cfg.runtime.as_str() {
            "vllm" => vllm_argv(&self.cfg, model_name, model, port, &slot),
            "sglang" => sglang_argv(&self.cfg, model_name, model, port, &slot),
            "mlx" => mlx_argv(&self.cfg, model, port),
            other => return Err(format!("unknown runtime '{other}'")),
        };
        let env_extra = slot_gpu_env(&self.cfg, idx, &slot);
        self.spawn_proc(
            &key,
            argv,
            port,
            "/v1/models",
            json!({"model": model_name, "slot": slot_name}),
            env_extra,
        )
        .await?;
        Ok(RuntimeTarget {
            url: format!("http://{}:{port}", self.cfg.host),
            api_model: Some(self.api_model(model_name)),
        })
    }

    pub async fn unload_slot(
        &self,
        model_name: Option<&str>,
        slot_name: &str,
    ) -> Result<(), String> {
        if self.cfg.runtime != "llamacpp" {
            let key = format!("server-{slot_name}");
            let held = self
                .proc_state(&key)
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            if model_name.is_none() || held.as_deref() == model_name {
                self.stop_proc(&key);
            }
            return Ok(());
        }
        let Some(name) = model_name else {
            return Ok(());
        };
        // Issue #27: dedicated CPU slot servers are stopped directly; they
        // need no HTTP unload round-trip and are never touched through the
        // shared GPU router.
        if let Some(s) = slots_or_default(&self.cfg)
            .into_iter()
            .find(|s| s.name == slot_name)
        {
            if crate::device::explicit_cpu(&s) {
                let key = format!("server-{slot_name}");
                if self.proc_running(&key)
                    && self.proc_state(&key).get("model").and_then(Value::as_str) == Some(name)
                {
                    self.stop_proc(&key);
                }
                return Ok(());
            }
        }
        let st = self.llamacpp_statuses().await;
        if !matches!(
            st.get(name).map(String::as_str),
            Some("loaded" | "loading" | "sleeping")
        ) {
            return Ok(());
        }
        let busy_limit = self.cfg.busy_timeout.unwrap_or(600);
        let mut waited = 0_u64;
        while waited < busy_limit {
            let q_url = format!("{}/slots?model={name}&autoload=false", self.base_url());
            let Ok((200..=299, Value::Array(arr))) = http_client::get_json(&q_url, &[], 3.0).await
            else {
                break;
            };
            if !arr
                .iter()
                .any(|s| s.get("is_processing").and_then(Value::as_bool) == Some(true))
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            waited += 2;
        }
        let unload_url = format!("{}/models/unload", self.base_url());
        let _ = http_client::post_json(&unload_url, &[], &json!({"model": name}), 120.0).await;
        for _ in 0..120 {
            let st = self.llamacpp_statuses().await;
            if !matches!(
                st.get(name).map(String::as_str),
                Some("loaded" | "loading" | "sleeping")
            ) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(format!("model '{name}' did not unload"))
    }
}

#[cfg(test)]
mod tests {
    use super::parse_tasklist_csv_alive;

    #[test]
    fn matching_row_is_alive() {
        let out = "\"llama-server.exe\",\"1234\",\"Console\",\"1\",\"100,000 K\"\r\n";
        assert!(parse_tasklist_csv_alive(out, 1234));
        assert!(!parse_tasklist_csv_alive(out, 9999));
    }

    #[test]
    fn info_no_tasks_is_not_alive() {
        let out = "INFO: No tasks are running which match the specified criteria.\r\n";
        assert!(!parse_tasklist_csv_alive(out, 1234));
    }

    #[test]
    fn blank_output_is_not_alive() {
        assert!(!parse_tasklist_csv_alive("", 1234));
        assert!(!parse_tasklist_csv_alive("\r\n", 1234));
    }

    /// A tracked child must be reaped when stopped: without tracking, the
    /// zombie keeps answering kill(pid, 0) and stop_pid() waits out its full
    /// 60s+10s timeout before giving up.
    #[cfg(unix)]
    #[test]
    fn stop_pid_reaps_tracked_child_quickly() {
        use super::{pid_alive, stop_pid, track_child};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep 30");
        let pid = child.id() as i64;
        track_child(child);
        let start = Instant::now();
        stop_pid(pid);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "stop_pid took {elapsed:?}; zombie child was not reaped"
        );
        assert!(!pid_alive(pid), "child still reported alive after stop_pid");
    }
}
