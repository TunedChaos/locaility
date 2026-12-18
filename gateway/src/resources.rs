//! User-configurable resource reserves.
//!
//! The `resources` config section keeps RAM, VRAM, CPU threads and disk free
//! for the rest of the system. Each reserve is a number of GiB (or a thread
//! count), a percentage string such as "15%", or an object
//! {"fraction": 0.15, "min_gib": 2}. A preset sets the defaults:
//! dedicated (minimal reserve), shared (the default, the historical values),
//! and light (leaves more for other work). Explicit keys override the preset.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reserve {
    /// Fraction of the total (0.15 = 15%).
    pub fraction: f64,
    /// Minimum reserve in GiB.
    pub min_gib: f64,
}

impl Reserve {
    pub fn gib(self, total_gib: f64) -> f64 {
        (total_gib * self.fraction).max(self.min_gib)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reserves {
    pub preset: String,
    pub ram: Reserve,
    pub vram: Reserve,
    pub disk_fraction: f64,
    pub disk_min_gib: f64,
    pub cpu_threads: usize,
}

impl Reserves {
    pub fn disk_gib(&self, disk_free_gib: f64) -> f64 {
        (disk_free_gib * self.disk_fraction).max(self.disk_min_gib)
    }
}

pub fn preset(name: &str) -> Option<Reserves> {
    let make = |preset: &str, frac: f64, min: f64, dfrac: f64, dmin: f64, cpu: usize| Reserves {
        preset: preset.to_string(),
        ram: Reserve {
            fraction: frac,
            min_gib: min,
        },
        vram: Reserve {
            fraction: frac,
            min_gib: min,
        },
        disk_fraction: dfrac,
        disk_min_gib: dmin,
        cpu_threads: cpu,
    };
    match name {
        "dedicated" => Some(make("dedicated", 0.05, 0.5, 0.02, 5.0, 0)),
        "shared" => Some(make("shared", 0.15, 2.0, 0.10, 20.0, 0)),
        "light" => Some(make("light", 0.30, 4.0, 0.20, 40.0, 2)),
        _ => None,
    }
}

fn parse_reserve(
    v: &Value,
    base: Reserve,
    total_hint_disk: bool,
) -> Option<(Reserve, Option<f64>)> {
    let _ = total_hint_disk;
    match v {
        Value::Number(n) => n.as_f64().filter(|x| *x >= 0.0).map(|g| {
            (
                Reserve {
                    fraction: 0.0,
                    min_gib: g,
                },
                None,
            )
        }),
        Value::String(s) => {
            let t = s.trim();
            if let Some(p) = t.strip_suffix('%') {
                p.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|x| (0.0..=100.0).contains(x))
                    .map(|p| {
                        (
                            Reserve {
                                fraction: p / 100.0,
                                min_gib: 0.0,
                            },
                            None,
                        )
                    })
            } else {
                let lower = t.to_ascii_lowercase();
                let num = ["gib", "gb", "g"]
                    .iter()
                    .find_map(|suf| lower.strip_suffix(suf))
                    .unwrap_or(lower.as_str())
                    .trim();
                num.parse::<f64>().ok().filter(|x| *x >= 0.0).map(|g| {
                    (
                        Reserve {
                            fraction: 0.0,
                            min_gib: g,
                        },
                        None,
                    )
                })
            }
        }
        Value::Object(o) => {
            let mut r = base;
            if let Some(f) = o.get("fraction").and_then(Value::as_f64) {
                r.fraction = f.clamp(0.0, 1.0);
            }
            if let Some(m) = o.get("min_gib").and_then(Value::as_f64) {
                r.min_gib = m.max(0.0);
            }
            Some((r, None))
        }
        _ => None,
    }
}

/// Resolve reserves from the whole config (reads `resources`).
pub fn from_config(cfg: &Value) -> Reserves {
    let res = cfg.get("resources");
    let name = res
        .and_then(|r| r.get("preset"))
        .and_then(Value::as_str)
        .unwrap_or("shared");
    let mut out = preset(name).unwrap_or_else(|| preset("shared").unwrap());
    let Some(res) = res else { return out };
    if let Some(v) = res.get("reserved_ram") {
        if let Some((r, _)) = parse_reserve(v, out.ram, false) {
            out.ram = r;
        }
    }
    if let Some(v) = res.get("reserved_vram") {
        if let Some((r, _)) = parse_reserve(v, out.vram, false) {
            out.vram = r;
        }
    }
    if let Some(v) = res.get("reserved_disk") {
        if let Some((r, _)) = parse_reserve(
            v,
            Reserve {
                fraction: out.disk_fraction,
                min_gib: out.disk_min_gib,
            },
            true,
        ) {
            out.disk_fraction = r.fraction;
            out.disk_min_gib = r.min_gib;
        }
    }
    if let Some(c) = res.get("reserved_cpu_threads").and_then(Value::as_u64) {
        out.cpu_threads = c as usize;
    }
    out
}

/// Threads llama-server may use once `reserved` threads are kept free.
/// None when nothing is reserved or the count is unknown.
pub fn thread_limit(cpus: usize, reserved: usize) -> Option<usize> {
    if reserved == 0 || cpus == 0 {
        return None;
    }
    Some(cpus.saturating_sub(reserved).max(1))
}

/// True when the user already set llama-server threads in `server_args`.
pub fn threads_set(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(a.as_str(), "-t" | "--threads" | "-tb" | "--threads-batch")
            || a.starts_with("--threads=")
            || a.starts_with("--threads-batch=")
    })
}

/// Load reserves from `<state_dir>/config.json`; defaults when missing.
pub fn load(state_dir: &std::path::Path) -> Reserves {
    from_config(&state_config(state_dir))
}

fn state_config(state_dir: &std::path::Path) -> Value {
    std::fs::read_to_string(state_dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null)
}

/// `resources.load_queue_timeout_s` from `<state_dir>/config.json`; None when
/// the key is unset or unreadable. The reserve gate uses it to bound how long
/// a load waits for the resource reserve; the gateway `queue_timeout_s` is
/// the default when this is None (see crate::reserve_gate).
pub fn load_queue_timeout_s(state_dir: &std::path::Path) -> Option<f64> {
    state_config(state_dir)
        .get("resources")?
        .get("load_queue_timeout_s")?
        .as_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_matches_historical_defaults() {
        let r = from_config(&json!({}));
        assert_eq!(r.preset, "shared");
        assert!((r.ram.gib(24.0) - 3.6).abs() < 1e-9);
        assert!((r.ram.gib(8.0) - 2.0).abs() < 1e-9);
        assert_eq!(r.disk_gib(100.0), 20.0);
        assert_eq!(r.disk_gib(500.0), 50.0);
    }

    #[test]
    fn presets_and_overrides() {
        let d = from_config(&json!({"resources": {"preset": "dedicated"}}));
        assert!((d.ram.gib(24.0) - 1.2).abs() < 1e-9);
        let l = from_config(&json!({"resources": {"preset": "light"}}));
        assert_eq!(l.cpu_threads, 2);
        let o = from_config(&json!({"resources": {
            "preset": "shared", "reserved_vram": "10%", "reserved_ram": 3,
            "reserved_disk": {"fraction": 0.05, "min_gib": 10}, "reserved_cpu_threads": 4}}));
        assert!((o.vram.gib(20.0) - 2.0).abs() < 1e-9);
        assert!((o.ram.gib(64.0) - 3.0).abs() < 1e-9);
        assert_eq!(o.disk_gib(100.0), 10.0);
        assert_eq!(o.cpu_threads, 4);
    }
}

/// State directory: LOCAILITY_STATE, else ~/.local/state/locaility.
pub fn state_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("LOCAILITY_STATE").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir).join("locaility");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    std::path::PathBuf::from(home).join(".local/state/locaility")
}

fn meminfo_gib(key: &str) -> Option<f64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let kb: f64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
            return Some(kb / 1024.0 / 1024.0);
        }
    }
    None
}

/// Live check before a model load. Returns Err(reason) when loading a model of
/// `need_gib` would leave less free RAM than the RAM reserve, or less free VRAM
/// than the VRAM reserve on GPU profiles. Unknown values skip that check.
pub fn check_load(state_dir: &std::path::Path, need_gib: Option<f64>) -> Result<(), String> {
    if std::env::var_os("LOCAILITY_SKIP_RESERVE_CHECK").is_some() {
        return Ok(());
    }
    let r = load(state_dir);
    let need = need_gib.unwrap_or(0.0);
    if let Some(avail) = meminfo_gib("MemAvailable:") {
        let total = meminfo_gib("MemTotal:").unwrap_or(avail);
        let reserve = r.ram.gib(total);
        if avail - need < reserve {
            return Err(format!(
                "resource reserve: loading needs about {need:.1} GiB RAM, {avail:.1} GiB free, reserve {reserve:.1} GiB (resources preset {})",
                r.preset
            ));
        }
    }
    if let Ok(info) = crate::hardware::detect_info() {
        let profile = info.profile.clone();
        if profile != "cpu" {
            let accel: Vec<_> = info
                .gpus
                .iter()
                .filter(|g| g.vendor == "nvidia" || g.vendor == "amd")
                .collect();
            let total: f64 = accel.iter().map(|g| g.vram_total_mib as f64 / 1024.0).sum();
            let free: f64 = accel.iter().map(|g| g.vram_free_mib as f64 / 1024.0).sum();
            if total > 0.0 {
                let reserve = r.vram.gib(total);
                if free - need < reserve {
                    return Err(format!(
                        "resource reserve: loading needs about {need:.1} GiB VRAM, {free:.1} GiB free, reserve {reserve:.1} GiB (resources preset {})",
                        r.preset
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod load_tests {
    #[test]
    fn skip_env_disables_check() {
        let _g = crate::kit::test_env::EnvGuard::set("LOCAILITY_SKIP_RESERVE_CHECK", "1");
        let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-test");
        assert!(super::check_load(&dir, Some(1e9)).is_ok());
    }

    #[test]
    fn load_queue_timeout_s_reads_config() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-timeout-test");
        // No config at all: no override, the caller default applies.
        assert_eq!(super::load_queue_timeout_s(&dir), None);
        std::fs::write(
            dir.join("config.json"),
            r#"{"resources": {"load_queue_timeout_s": 42.5}}"#,
        )
        .unwrap();
        assert_eq!(super::load_queue_timeout_s(&dir), Some(42.5));
        // A JSON integer is a valid number of seconds; 0 means refuse at once.
        std::fs::write(
            dir.join("config.json"),
            r#"{"resources": {"load_queue_timeout_s": 0}}"#,
        )
        .unwrap();
        assert_eq!(super::load_queue_timeout_s(&dir), Some(0.0));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_queue_timeout_s_missing_or_invalid() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-reserve-timeout-test2");
        std::fs::write(
            dir.join("config.json"),
            r#"{"gateway": {"queue_timeout_s": 600}}"#,
        )
        .unwrap();
        assert_eq!(super::load_queue_timeout_s(&dir), None);
        std::fs::write(
            dir.join("config.json"),
            r#"{"resources": {"load_queue_timeout_s": "soon"}}"#,
        )
        .unwrap();
        assert_eq!(super::load_queue_timeout_s(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
