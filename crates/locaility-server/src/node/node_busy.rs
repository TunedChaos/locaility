// crates/locaility-server/src/node/node_busy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Worker host + GPU busy guard and disk-reserve-gated `--cache` budget for
//! Mode B `/rpc/start` (and M5 `/distributed/start`).

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hardware::GIB;
use crate::node::NodeState;

pub const DEFAULT_CPU_LOAD_MAX_PCT: f64 = 70.0;
pub const RPC_CACHE_HEADROOM_FACTOR: f64 = 1.15;

const COMPILER_NAMES: &[&str] = &[
    "cargo", "rustc", "clang++", "clang", "cc1plus", "cc1", "g++", "gcc", "ld.lld", "mold",
    "ninja", "cmake",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusyGuardConfig {
    pub cpu_load_max_pct: f64,
    pub detect_compilers: bool,
    pub protected_processes: Vec<String>,
}

impl Default for BusyGuardConfig {
    fn default() -> Self {
        Self {
            cpu_load_max_pct: DEFAULT_CPU_LOAD_MAX_PCT,
            detect_compilers: true,
            protected_processes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerShardBudget {
    pub usable_vram_gib: f64,
    pub usable_ram_gib: f64,
    pub cache_enabled: bool,
    pub usable_disk_gib: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusyRejection {
    pub reason: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RpcStartRequest {
    pub session_id: String,
    pub coordinator_id: String,
    pub model: String,
    pub need_vram_gib: f64,
    pub need_ram_gib: f64,
    pub device: String,
    pub gpus: Vec<Value>,
}

fn push_string_array(dst: &mut Vec<String>, val: Option<&Value>) {
    let Some(arr) = val.and_then(Value::as_array) else {
        return;
    };
    for item in arr.iter().filter_map(Value::as_str) {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !dst.iter().any(|e| e.eq_ignore_ascii_case(trimmed)) {
            dst.push(trimmed.to_string());
        }
    }
}

pub fn load_busy_guard_config(config_path: &Path) -> BusyGuardConfig {
    let mut out = BusyGuardConfig::default();
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return out;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };
    let node_obj = val.get("node");
    let guard_obj = node_obj
        .and_then(|n| n.get("busy_guard"))
        .or_else(|| val.get("busy_guard"));
    if let Some(pct) = guard_obj
        .and_then(|g| g.get("cpu_load_max_pct"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        out.cpu_load_max_pct = pct.clamp(5.0, 100.0);
    }
    if let Some(det) = guard_obj
        .and_then(|g| g.get("detect_compilers"))
        .and_then(Value::as_bool)
    {
        out.detect_compilers = det;
    }
    push_string_array(&mut out.protected_processes, val.get("protected_processes"));
    push_string_array(
        &mut out.protected_processes,
        node_obj.and_then(|n| n.get("protected_processes")),
    );
    push_string_array(
        &mut out.protected_processes,
        guard_obj.and_then(|g| g.get("protected_processes")),
    );
    out
}

fn path_basename(raw: &str) -> &str {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    base.strip_suffix(".exe").unwrap_or(base)
}

fn is_version_or_help_only(cmdline: &str) -> bool {
    let mut args = cmdline.split_whitespace().skip(1).peekable();
    if args.peek().is_none() {
        return false;
    }
    args.all(|tok| {
        matches!(
            tok,
            "--version" | "-V" | "-v" | "-dumpversion" | "--help" | "-h"
        )
    })
}

pub fn matches_compiler_proc(name: &str, cmdline: &str) -> Option<&'static str> {
    let base = path_basename(name).to_ascii_lowercase();
    if base.is_empty() || matches!(base.as_str(), "rust-analyzer" | "clangd") {
        return None;
    }
    let lower_cmd = cmdline.to_ascii_lowercase();
    if lower_cmd.contains("--transport stdio") || lower_cmd.contains("--transport=stdio") {
        return None;
    }
    if is_version_or_help_only(cmdline) {
        return None;
    }
    COMPILER_NAMES.iter().copied().find(|&c| base == c)
}

pub fn matches_protected_proc(protected: &[String], name: &str, cmdline: &str) -> Option<String> {
    let proc_base = path_basename(name);
    for raw in protected {
        let want = raw.trim();
        if want.is_empty() {
            continue;
        }
        let want_base = path_basename(want);
        if proc_base.eq_ignore_ascii_case(want_base) {
            return Some(want.to_string());
        }
        for tok in cmdline.split_whitespace() {
            if tok.starts_with('-') {
                continue;
            }
            if path_basename(tok).eq_ignore_ascii_case(want_base) {
                return Some(want.to_string());
            }
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_loadavg_pct(loadavg_text: &str, cpu_count: usize) -> Option<f64> {
    let load_1m = loadavg_text
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let cores = cpu_count.max(1) as f64;
    Some((load_1m / cores) * 100.0)
}

pub fn current_cpu_load_pct(cpu_count: usize) -> Option<f64> {
    if let Ok(raw) = std::env::var("LOCAILITY_TEST_CPU_LOAD_PCT") {
        if let Ok(v) = raw.trim().parse::<f64>() {
            if v.is_finite() && v >= 0.0 {
                return Some(v);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(txt) = std::fs::read_to_string("/proc/loadavg") {
            return parse_proc_loadavg_pct(&txt, cpu_count);
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut avg = [0.0f64; 1];
        let got = unsafe { libc::getloadavg(avg.as_mut_ptr(), 1) };
        if got == 1 && avg[0].is_finite() && avg[0] >= 0.0 {
            return Some((avg[0] / (cpu_count.max(1) as f64)) * 100.0);
        }
    }
    let _ = cpu_count;
    None
}

pub fn can_enable_rpc_cache(
    disk_free_bytes: u64,
    disk_reserve_gib: f64,
    shard_need_gib: f64,
) -> bool {
    let disk_free_gib = disk_free_bytes as f64 / (GIB as f64);
    let usable = (disk_free_gib - disk_reserve_gib.max(0.0)).max(0.0);
    let required = (RPC_CACHE_HEADROOM_FACTOR * shard_need_gib.max(0.0)).max(0.25);
    usable + 1e-9 >= required
}

fn requested_gpu_filter(gpus: &[Value]) -> BTreeSet<usize> {
    gpus.iter()
        .filter_map(|v| {
            v.as_u64()
                .map(|n| n as usize)
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<usize>().ok()))
        })
        .collect()
}

pub async fn check_worker_busy_for_shard(
    state: &NodeState,
    req: &RpcStartRequest,
) -> Result<WorkerShardBudget, BusyRejection> {
    if state.download_gate.try_lock().is_err() {
        return Err(BusyRejection {
            reason: "download_active",
            message: "worker has an active model download in progress".to_string(),
        });
    }
    let loaded_assignments = {
        let rt = state.rt.lock().await;
        rt.assignments().await
    };
    if !loaded_assignments.is_empty() {
        let summary = loaded_assignments
            .iter()
            .map(|(s, m)| format!("{s}={m}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(BusyRejection {
            reason: "slot_loaded",
            message: format!("worker currently has loaded inference slot(s): {summary}"),
        });
    }
    let is_cpu_shard = req.device.eq_ignore_ascii_case("cpu");
    if !is_cpu_shard {
        let energy_snap = crate::node_energy::sample_once(state).await;
        if energy_snap.on_battery_active {
            return Err(BusyRejection {
                reason: "ups_on_battery",
                message: energy_snap
                    .block_reason
                    .unwrap_or_else(|| "worker UPS is on battery power".to_string()),
            });
        }
    }

    let guard_cfg = load_busy_guard_config(&state.config_path);
    let procs = crate::app_guard::scan_processes();
    for proc in &procs {
        if let Some(matched) =
            matches_protected_proc(&guard_cfg.protected_processes, &proc.name, &proc.cmdline)
        {
            return Err(BusyRejection {
                reason: "protected_process_running",
                message: format!(
                    "worker is running protected process '{matched}' (pid {})",
                    proc.pid
                ),
            });
        }
        if guard_cfg.detect_compilers {
            if let Some(comp) = matches_compiler_proc(&proc.name, &proc.cmdline) {
                return Err(BusyRejection {
                    reason: "compiler_running",
                    message: format!("worker is busy compiling ('{comp}', pid {})", proc.pid),
                });
            }
        }
    }

    let assessment = crate::app_guard::assess_from_state(&state.state_dir);
    if assessment.defer_heavy_jobs {
        return Err(BusyRejection {
            reason: "app_guard_defer",
            message: format!(
                "worker app guard deferred heavy jobs: {}",
                assessment
                    .reason
                    .unwrap_or_else(|| "active heavy application".to_string())
            ),
        });
    }

    let hw = crate::hardware::detect_info().unwrap_or_else(|_| crate::hardware::detect(None));
    if let Some(load_pct) = current_cpu_load_pct(hw.cpu_count.max(1)) {
        if load_pct >= guard_cfg.cpu_load_max_pct {
            return Err(BusyRejection {
                reason: "cpu_load_high",
                message: format!(
                    "worker CPU load {:.1}% >= {:.1}% threshold",
                    load_pct, guard_cfg.cpu_load_max_pct
                ),
            });
        }
    }

    let reserves = crate::resources::load(&state.state_dir);
    let ram_total_gib = hw.ram_total_bytes as f64 / (GIB as f64);
    let ram_free_gib = hw.ram_available_bytes as f64 / (GIB as f64);
    let ram_reserve_gib = reserves.ram.gib(ram_total_gib);
    let usable_ram_gib = (ram_free_gib - ram_reserve_gib - assessment.extra_ram_gib).max(0.0);

    let gpu_filter = requested_gpu_filter(&req.gpus);
    let accel_gpus: Vec<_> = hw
        .gpus
        .iter()
        .filter(|g| {
            (matches!(g.vendor.as_str(), "nvidia" | "amd" | "apple") || g.unified == Some(true))
                && (gpu_filter.is_empty() || gpu_filter.contains(&g.index))
        })
        .collect();
    let vram_total_gib: f64 = accel_gpus
        .iter()
        .map(|g| g.vram_total_mib as f64 / 1024.0)
        .sum();
    let vram_free_gib: f64 = accel_gpus
        .iter()
        .map(|g| g.vram_free_mib as f64 / 1024.0)
        .sum();
    let vram_reserve_gib = reserves.vram.gib(vram_total_gib);
    let usable_vram_gib = if vram_total_gib > 0.0 {
        (vram_free_gib - vram_reserve_gib - assessment.extra_vram_gib).max(0.0)
    } else {
        0.0
    };

    if !is_cpu_shard && req.need_vram_gib > usable_vram_gib + 1e-9 {
        return Err(BusyRejection {
            reason: "insufficient_vram",
            message: format!(
                "worker usable VRAM {:.2} GiB (free {:.2} GiB, reserve {:.2} GiB) < required {:.2} GiB",
                usable_vram_gib, vram_free_gib, vram_reserve_gib, req.need_vram_gib
            ),
        });
    }
    if req.need_ram_gib > usable_ram_gib + 1e-9 {
        return Err(BusyRejection {
            reason: "insufficient_ram",
            message: format!(
                "worker usable RAM {:.2} GiB (free {:.2} GiB, reserve {:.2} GiB) < required {:.2} GiB",
                usable_ram_gib, ram_free_gib, ram_reserve_gib, req.need_ram_gib
            ),
        });
    }

    let disk_free_gib = hw.disk_free_bytes as f64 / (GIB as f64);
    let disk_reserve_gib = reserves.disk_gib(disk_free_gib);
    let usable_disk_gib = (disk_free_gib - disk_reserve_gib).max(0.0);
    let shard_need_gib = if is_cpu_shard {
        req.need_ram_gib
    } else {
        req.need_vram_gib.max(req.need_ram_gib)
    };
    let cache_enabled = can_enable_rpc_cache(hw.disk_free_bytes, disk_reserve_gib, shard_need_gib);

    Ok(WorkerShardBudget {
        usable_vram_gib: (usable_vram_gib * 100.0).round() / 100.0,
        usable_ram_gib: (usable_ram_gib * 100.0).round() / 100.0,
        cache_enabled,
        usable_disk_gib: (usable_disk_gib * 100.0).round() / 100.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use serde_json::json;

    use crate::events::EventBus;
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
    use crate::node::test_state_with_control_opts;

    #[test]
    fn compiler_detection_matches_toolchains_and_skips_version_probes_or_lsp() {
        for (name, cmdline, expected) in [
            ("cargo", "cargo build --release -j 8", "cargo"),
            (
                "rustc",
                "/usr/bin/rustc --crate-name gateway src/main.rs",
                "rustc",
            ),
            ("clang++", "clang++ -O3 -c kernel.cpp", "clang++"),
            (
                "cc1plus",
                "/usr/libexec/gcc/x86_64/cc1plus -quiet",
                "cc1plus",
            ),
            (
                "ld.lld",
                "ld.lld -flavor gnu -o target/release/app",
                "ld.lld",
            ),
            ("mold", "mold -run cargo test", "mold"),
            ("ninja", "ninja -C build", "ninja"),
            ("cmake", "cmake --build out --parallel 8", "cmake"),
        ] {
            assert_eq!(
                matches_compiler_proc(name, cmdline),
                Some(expected),
                "expected ({name}, {cmdline}) to match {expected}"
            );
        }

        for (name, cmdline) in [
            ("rustc", "rustc --version"),
            ("cargo", "cargo -V"),
            ("gcc", "gcc -dumpversion"),
            ("rust-analyzer", "rust-analyzer"),
            ("clangd", "clangd --background-index"),
            ("cargo-mcp", "cargo-mcp --transport stdio"),
            ("bash", "cat cargo.toml"),
        ] {
            assert_eq!(
                matches_compiler_proc(name, cmdline),
                None,
                "expected ({name}, {cmdline}) not to trigger compiler guard"
            );
        }
    }

    #[test]
    fn protected_processes_match_exact_basename_or_cmdline_token_without_substring_false_positive()
    {
        let protected = vec!["kraken-bot".to_string(), "freqtrade".to_string()];
        assert_eq!(
            matches_protected_proc(&protected, "kraken-bot", "/opt/bots/kraken-bot --live"),
            Some("kraken-bot".to_string())
        );
        assert_eq!(
            matches_protected_proc(&protected, "python3", "python3 /srv/freqtrade trade -c cfg"),
            Some("freqtrade".to_string())
        );
        assert_eq!(
            matches_protected_proc(&protected, "kraken-bot-viewer", "kraken-bot-viewer"),
            None
        );
        assert_eq!(
            matches_protected_proc(&protected, "tail", "tail -f /var/log/freqtrade.log"),
            None
        );
    }

    #[test]
    fn cpu_load_and_disk_cache_budget_enforce_thresholds() {
        assert_eq!(
            parse_proc_loadavg_pct("6.40 3.10 1.00 2/500 1234\n", 8),
            Some(80.0)
        );
        assert_eq!(
            parse_proc_loadavg_pct("2.00 1.00 0.50 1/400 1234", 8),
            Some(25.0)
        );
        assert_eq!(parse_proc_loadavg_pct("", 8), None);

        assert!(can_enable_rpc_cache(50 * GIB, 20.0, 20.0));
        assert!(!can_enable_rpc_cache(50 * GIB, 20.0, 28.0));
    }

    #[test]
    fn worker_busy_gate_rejects_downloads_compilers_protected_cpu_and_memory_shortfall() {
        let _env_lock = lock_env();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = unique_temp_dir("node-busy-gate");
            std::fs::write(
                dir.join("config.json"),
                serde_json::to_string_pretty(&json!({
                    "schema_version": 1,
                    "resources": {
                        "preset": "dedicated",
                        "reserved_vram": 2.0,
                        "reserved_ram": 4.0,
                        "reserved_disk": 10.0
                    },
                    "node": {
                        "protected_processes": ["kraken-bot"]
                    }
                }))
                .unwrap(),
            )
            .unwrap();

            let hw_path = dir.join("hw.json");
            std::fs::write(
                &hw_path,
                serde_json::to_string(&json!({
                    "os": "linux",
                    "arch": "x86_64",
                    "cpu": "Test CPU",
                    "cpu_count": 16,
                    "ram_total_bytes": 64 * GIB,
                    "ram_available_bytes": 48 * GIB,
                    "gpus": [{
                        "vendor": "nvidia",
                        "index": 0,
                        "name": "Test GPU 16G",
                        "vram_total_mib": 16384,
                        "vram_free_mib": 14336,
                        "unified": false
                    }],
                    "gpu_count": 1,
                    "disk_free_bytes": 60 * GIB,
                    "profile": "llamacpp-single"
                }))
                .unwrap(),
            )
            .unwrap();

            let _hw_env = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
            let _procs_idle = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
            let _cpu_idle = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "12.0");

            let state = test_state_with_control_opts(
                Arc::new(EventBus::new()),
                Some("tok"),
                Some("worker-a"),
                dir.clone(),
                false,
                false,
                true,
            );
            let req = RpcStartRequest {
                session_id: "0123456789abcdef0123456789abcdef".into(),
                coordinator_id: "81ca569b-272b-4cbf-862c-c2802f4416c4".into(),
                model: "big-70b".into(),
                need_vram_gib: 8.0,
                need_ram_gib: 2.0,
                device: "gpu".into(),
                gpus: Vec::new(),
            };

            let budget = check_worker_busy_for_shard(&state, &req)
                .await
                .expect("idle worker should accept shard");
            assert!(budget.usable_vram_gib >= 11.5);
            assert!(budget.cache_enabled);

            {
                let _dl = state.download_gate.lock().await;
                let err = check_worker_busy_for_shard(&state, &req)
                    .await
                    .expect_err("active download must block shard");
                assert_eq!(err.reason, "download_active");
            }

            {
                let _comp = EnvGuard::set(
                    "LOCAILITY_TEST_PROCESSES",
                    r#"[{"pid":4100,"name":"rustc","cmdline":"rustc --edition 2021 src/lib.rs","rss_gib":1.2}]"#,
                );
                let err = check_worker_busy_for_shard(&state, &req)
                    .await
                    .expect_err("active compiler must block shard");
                assert_eq!(err.reason, "compiler_running");
            }

            {
                let _bot = EnvGuard::set(
                    "LOCAILITY_TEST_PROCESSES",
                    r#"[{"pid":4200,"name":"kraken-bot","cmdline":"/opt/kraken-bot --live","rss_gib":0.4}]"#,
                );
                let err = check_worker_busy_for_shard(&state, &req)
                    .await
                    .expect_err("protected trading bot must block shard");
                assert_eq!(err.reason, "protected_process_running");
            }

            {
                let _high_cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "74.5");
                let err = check_worker_busy_for_shard(&state, &req)
                    .await
                    .expect_err("high CPU load must block shard");
                assert_eq!(err.reason, "cpu_load_high");
            }

            let mut huge_req = req.clone();
            huge_req.need_vram_gib = 13.5;
            let err = check_worker_busy_for_shard(&state, &huge_req)
                .await
                .expect_err("VRAM shortfall must block shard");
            assert_eq!(err.reason, "insufficient_vram");

            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
