// gateway/src/finder/actions.rs
//! Machine state, download locks, download commands, verification, config
//! registration, and SQLite pending-download queue for `llm-find`.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::clock;
use crate::config::{Config, ModelSpec};
use crate::finder::estimate::{in_window_hm, MemEstimate, SlotBudget};
use crate::finder::hf::find_quant_label;
use crate::finder::{
    FindError, DEFAULT_DISK_MARGIN_GIB, DEFAULT_LARGE_GIB, DEFAULT_QUIET_HOURS, GIB,
    SMALL_SUFFIXES, WEIGHT_EXT,
};
use crate::hardware;
use crate::http_client;
use crate::kit;
use crate::planner;
use crate::runtime;
use crate::selector;

#[derive(Debug, Clone, Serialize)]
pub struct MachineState {
    pub hub: String,
    pub profile: String,
    pub memory_budget_gib: f64,
    pub disk_free_gib: f64,
    pub ram_free_gib: f64,
    #[serde(skip_serializing)]
    pub slots: Vec<SlotBudget>,
    #[serde(rename = "slots")]
    pub slots_json: Vec<Value>,
    pub kv_factor: f64,
    pub quiet_hours: String,
    pub inside_quiet: bool,
    pub large_download_gib: f64,
    pub disk_margin_gib: f64,
    pub usable_disk_gib: f64,
    pub download_running: bool,
    pub local_time: String,
}

pub fn machine_state(cfg: &Value, state_dir: &Path, max_gb: Option<f64>) -> MachineState {
    let info = hardware::detect_info().unwrap_or_default();
    let profile = if info.profile.is_empty() {
        "cpu".to_string()
    } else {
        info.profile.clone()
    };
    let bud = hardware::budgets(&info, &profile);
    let finder_obj = cfg.get("finder").and_then(Value::as_object);
    let quiet_hours = finder_obj
        .and_then(|f| f.get("quiet_hours"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_QUIET_HOURS)
        .to_string();
    let large_gib = finder_obj
        .and_then(|f| f.get("large_download_gib"))
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_LARGE_GIB);
    let disk_margin_gib = finder_obj
        .and_then(|f| f.get("disk_margin_gib"))
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_DISK_MARGIN_GIB);
    // A configured `resources` section raises the disk margin to its disk reserve.
    let disk_margin_gib = if cfg.get("resources").is_some()
        && finder_obj.and_then(|f| f.get("disk_margin_gib")).is_none()
    {
        disk_margin_gib.max(crate::resources::from_config(cfg).disk_gib(bud.disk_free_gib))
    } else {
        disk_margin_gib
    };

    let rt_name = planner::profile_runtime(&profile);
    let kv_factor = if rt_name == "llamacpp" { 0.5 } else { 1.0 };

    let mut slots = Vec::new();
    let mut slots_json = Vec::new();
    if let Some(arr) = cfg
        .get("slots")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        for s in arr {
            let name = s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("slot")
                .to_string();
            let role = s
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("general")
                .to_string();
            let mem = max_gb.or_else(|| s.get("memory_gib").and_then(Value::as_f64));
            let conc = s
                .get("max_concurrency")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            slots.push(SlotBudget {
                name: name.clone(),
                role: role.clone(),
                memory_gib: mem,
            });
            slots_json.push(json!({
                "name": name,
                "role": role,
                "memory_gib": mem,
                "max_concurrency": conc,
            }));
        }
    } else {
        let mem = max_gb.unwrap_or((bud.memory_budget_gib * 10.0).round() / 10.0);
        slots.push(SlotBudget {
            name: "slot1".to_string(),
            role: "general".to_string(),
            memory_gib: Some(mem),
        });
        slots_json.push(json!({
            "name": "slot1",
            "role": "general",
            "memory_gib": mem,
            "max_concurrency": 1,
        }));
    }

    let (hh, mm) = clock::local_hh_mm();
    let inside_quiet = in_window_hm(hh, mm, &quiet_hours);

    MachineState {
        hub: runtime::hf_hub_dir().display().to_string(),
        profile,
        memory_budget_gib: bud.memory_budget_gib,
        disk_free_gib: bud.disk_free_gib,
        ram_free_gib: info.ram_available_bytes as f64 / GIB,
        slots,
        slots_json,
        kv_factor,
        quiet_hours,
        inside_quiet,
        large_download_gib: large_gib,
        disk_margin_gib,
        usable_disk_gib: (bud.disk_free_gib - disk_margin_gib).max(0.0),
        download_running: download_lock_held(state_dir),
        local_time: clock::utc_now_iso(),
    }
}

pub fn download_lock_held(state_dir: &Path) -> bool {
    let lock_path = state_dir.join("download.lock");
    if !lock_path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

pub fn acquire_download_lock(state_dir: &Path) -> Result<File, FindError> {
    let lock_path = state_dir.join("download.lock");
    fs::create_dir_all(state_dir)
        .map_err(|e| FindError::new(format!("cannot create state dir: {e}"), 4))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            FindError::new(
                format!("cannot open download lock {}: {e}", lock_path.display()),
                4,
            )
        })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(FindError::new("another download is in progress", 4)),
        Err(e) => Err(FindError::new(format!("lock error: {e}"), 4)),
    }
}

pub fn save_config_with_backup(state_dir: &Path, cfg: &Value) -> Result<(), FindError> {
    let path = state_dir.join("config.json");
    if path.is_file() {
        let _ = kit::backup_file(&path, None, &clock::utc_compact_stamp());
    }
    let body = serde_json::to_string_pretty(cfg).unwrap_or_default();
    kit::atomic_write(&path, body.as_bytes(), None).map_err(|e| FindError::new(e, 2))
}

pub fn derive_name(repo: &str) -> String {
    let mut base = repo.rsplit('/').next().unwrap_or(repo).to_ascii_lowercase();
    if let Some(stripped) = base.strip_suffix("-gguf") {
        base = stripped.to_string();
    }
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

pub fn name_taken(name: &str, cfg: &Value) -> bool {
    match cfg.get("models") {
        Some(Value::Object(m)) if m.contains_key(name) => return true,
        Some(Value::Array(arr))
            if arr
                .iter()
                .any(|x| x.get("name").and_then(Value::as_str) == Some(name)) =>
        {
            return true;
        }
        _ => {}
    }
    cfg.get("tools")
        .and_then(Value::as_object)
        .is_some_and(|t| t.contains_key(name))
}

pub fn repo_slug(repo: &str) -> String {
    format!("models--{}", repo.replace('/', "--"))
}

pub fn quant_size(siblings: &[Value], quant: &str) -> u64 {
    let want = quant.to_ascii_uppercase();
    siblings
        .iter()
        .filter_map(|s| {
            let name = s.get("rfilename").and_then(Value::as_str)?;
            if !name.to_ascii_lowercase().ends_with(".gguf") {
                return None;
            }
            if find_quant_label(name).as_deref() == Some(want.as_str()) {
                Some(s.get("size").and_then(Value::as_u64).unwrap_or(0))
            } else {
                None
            }
        })
        .sum()
}

pub fn gguf_files(siblings: &[Value], quant: &str, want_mmproj: bool) -> Vec<String> {
    let want = quant.to_ascii_uppercase();
    let mut files: Vec<String> = siblings
        .iter()
        .filter_map(|s| {
            let name = s.get("rfilename").and_then(Value::as_str)?;
            let ok = name.to_ascii_lowercase().ends_with(".gguf")
                && find_quant_label(name).as_deref() == Some(want.as_str());
            ok.then(|| name.to_string())
        })
        .collect();
    if want_mmproj {
        for s in siblings {
            if let Some(name) = s.get("rfilename").and_then(Value::as_str) {
                if name.to_ascii_lowercase().contains("mmproj") && name.ends_with(".gguf") {
                    files.push(name.to_string());
                }
            }
        }
    }
    files
}

pub fn tool_files(siblings: &[Value], includes: &[String]) -> Vec<String> {
    if !includes.is_empty() {
        let wanted: HashSet<&str> = includes.iter().map(String::as_str).collect();
        return siblings
            .iter()
            .filter_map(|s| s.get("rfilename").and_then(Value::as_str))
            .filter(|r| wanted.contains(*r))
            .map(str::to_string)
            .collect();
    }
    let weights: Vec<&str> = siblings
        .iter()
        .filter_map(|s| s.get("rfilename").and_then(Value::as_str))
        .filter(|r| {
            WEIGHT_EXT
                .iter()
                .any(|ext| r.to_ascii_lowercase().ends_with(ext))
        })
        .collect();
    let st: Vec<&str> = weights
        .iter()
        .copied()
        .filter(|r| r.to_ascii_lowercase().ends_with(".safetensors"))
        .collect();
    let mut chosen = if st.is_empty() { weights } else { st };
    let chosen_set: HashSet<&str> = chosen.iter().copied().collect();
    for s in siblings {
        if let Some(r) = s.get("rfilename").and_then(Value::as_str) {
            let rl = r.to_ascii_lowercase();
            if !chosen_set.contains(r)
                && (SMALL_SUFFIXES.iter().any(|suf| rl.ends_with(suf))
                    || rl.starts_with("tokenizer"))
            {
                chosen.push(r);
            }
        }
    }
    chosen.into_iter().map(str::to_string).collect()
}

pub fn hf_cmd_argv(repo: &str, files: &[String]) -> Vec<String> {
    hf_cmd_argv_rev(repo, files, None)
}

pub fn hf_cmd_argv_rev(repo: &str, files: &[String], revision: Option<&str>) -> Vec<String> {
    let mut out = vec!["hf".into(), "download".into(), repo.into()];
    if let Some(rev) = revision.filter(|s| !s.is_empty()) {
        out.push("--revision".into());
        out.push(rev.to_string());
    }
    for f in files {
        out.push("--include".into());
        out.push(f.clone());
    }
    out
}

pub fn hf_cmd_display(repo: &str, files: &[String]) -> String {
    hf_cmd_display_rev(repo, files, None)
}

pub fn hf_cmd_display_rev(repo: &str, files: &[String], revision: Option<&str>) -> String {
    let rev_flag = revision
        .filter(|s| !s.is_empty())
        .map(|r| format!("--revision {r} "))
        .unwrap_or_default();
    let inc: Vec<String> = files.iter().map(|f| format!("--include \"{f}\"")).collect();
    format!(
        "env HF_HUB_DISABLE_TELEMETRY=1 HF_XET_NUM_CONCURRENT_RANGE_GETS=4 nice -n 19 ionice -c3 hf download {repo} {rev_flag}{}",
        inc.join(" ")
    )
}

pub fn run_download_cmd(argv: &[String], extra_env: &[(&str, &str)], display: Option<&str>) -> i32 {
    let mut cmd = if runtime::which("nice").is_some() {
        let mut c = Command::new("nice");
        c.arg("-n").arg("19").args(argv);
        c
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.env("HF_HUB_DISABLE_TELEMETRY", "1");
    cmd.env_remove("HF_HUB_ENABLE_HF_TRANSFER");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let echoed = display
        .map(str::to_string)
        .unwrap_or_else(|| argv.join(" "));
    // Diagnostics go to stderr so the MCP stdio JSON-RPC stream stays clean.
    eprintln!("+ {echoed}");
    cmd.status().map(|s| s.code().unwrap_or(1)).unwrap_or(127)
}

pub fn verify_files_and_hygiene(
    slug: &str,
    expected: &[(String, u64)],
    expected_sha256: &std::collections::BTreeMap<String, String>,
    inspect_gguf_templates: bool,
) -> Result<std::collections::BTreeMap<String, String>, FindError> {
    use crate::finder::gguf_header::{scan_gguf_file, GgufScanOutcome};

    let snaps_dir = runtime::hf_hub_dir().join(slug).join("snapshots");
    let snaps: Vec<_> = fs::read_dir(&snaps_dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    let mut verified_digests = std::collections::BTreeMap::new();
    for (rel, expected_sz) in expected {
        let matched_path = snaps.iter().find_map(|snap| {
            let p = snap.join(rel);
            fs::metadata(&p)
                .ok()
                .filter(|m| m.is_file() && (*expected_sz == 0 || m.len() == *expected_sz))
                .map(|_| p)
        });
        let Some(file_path) = matched_path else {
            return Err(FindError::new(
                format!("verification failed: {rel} is missing or has the wrong size in the hub cache; nothing registered"),
                9,
            ));
        };
        let (actual_sha, _) = crate::node_staging::sha256_file(&file_path)
            .map_err(|e| FindError::new(format!("digest check failed for {rel}: {e}"), 9))?;
        if let Some(want_sha) = expected_sha256.get(rel) {
            if !actual_sha.eq_ignore_ascii_case(want_sha) {
                let _ = fs::remove_file(&file_path);
                return Err(FindError::new(
                    format!(
                        "SHA-256 verification failed for {rel}: expected {want_sha}, got {actual_sha}; nothing registered"
                    ),
                    9,
                ));
            }
        }
        if rel.to_ascii_lowercase().ends_with(".gguf") {
            let outcome = scan_gguf_file(&file_path, inspect_gguf_templates)
                .map_err(|e| FindError::new(e, 9))?;
            match outcome {
                GgufScanOutcome::Clean { .. } => {}
                GgufScanOutcome::NonGgufMagic => {
                    let _ = fs::remove_file(&file_path);
                    return Err(FindError::new(
                        format!(
                            "GGUF header verification failed for {rel}: missing GGUF magic; nothing registered"
                        ),
                        9,
                    ));
                }
                GgufScanOutcome::MalformedGgufHeader(reason) => {
                    let _ = fs::remove_file(&file_path);
                    return Err(FindError::new(
                        format!(
                            "GGUF header verification failed for {rel}: {reason}; nothing registered"
                        ),
                        9,
                    ));
                }
                GgufScanOutcome::SuspiciousChatTemplate { findings } => {
                    let _ = fs::remove_file(&file_path);
                    return Err(FindError::new(
                        format!(
                            "GGUF chat_template security check failed for {rel} ({}); nothing registered",
                            findings.join("; ")
                        ),
                        9,
                    ));
                }
            }
        } else if rel.to_ascii_lowercase().ends_with(".bin") {
            if let Err(reason) = crate::finder::media_lora::verify_ggml_bin_magic(&file_path) {
                let _ = fs::remove_file(&file_path);
                return Err(FindError::new(
                    format!(
                        "GGML binary verification failed for {rel}: {reason}; nothing registered"
                    ),
                    9,
                ));
            }
        }
        verified_digests.insert(rel.clone(), actual_sha);
    }
    Ok(verified_digests)
}

pub struct RegisterGgufArgs<'a> {
    pub state_dir: &'a Path,
    pub name: &'a str,
    pub repo: &'a str,
    pub quant: &'a str,
    pub size_bytes: u64,
    pub cap: &'a str,
    pub date: &'a str,
    pub ctx: usize,
    pub est: Option<&'a MemEstimate>,
    pub slot: Option<&'a str>,
    pub params_b: Option<f64>,
    pub pinned_revision: Option<&'a str>,
    pub sha256_digests: &'a std::collections::BTreeMap<String, String>,
    pub hf_detail: Option<&'a Value>,
    pub license_id: Option<&'a str>,
    pub runtime: Option<&'a str>,
    pub adapter_of: Option<&'a str>,
    pub lora_scale: Option<f64>,
}

pub fn register_gguf(cfg: &mut Value, args: &RegisterGgufArgs<'_>) -> Result<(), FindError> {
    let obj = cfg.as_object_mut().unwrap();
    let models = obj
        .entry("models")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    let size_gib = ((args.size_bytes as f64 / GIB) * 100.0).round() / 100.0;
    let mem_gib = args
        .est
        .map(|e| (e.total_gib * 100.0).round() / 100.0)
        .unwrap_or_else(|| ((size_gib * 1.25).max(0.25) * 100.0).round() / 100.0);
    let mut entry = json!({
        "source": format!("{}:{}", args.repo, args.quant),
        "memory_gib": mem_gib,
        "size_gib": size_gib,
        "context": args.ctx,
        "roles": [args.cap],
        "capabilities": [args.cap],
        "pick": format!("added for {} on {}; not benchmarked", args.cap, args.date),
        "added_by": "llm-find",
        "added": args.date,
    });
    let mut facets: Vec<String> = Vec::new();
    let mut modalities: Vec<String> = Vec::new();
    if let Some((fp, seed)) = crate::facets::resolve_freeform_facet(args.cap) {
        if fp.as_str() != "general" {
            facets.push(fp.as_str().to_string());
        }
        if let Some(s) = seed {
            for m in s.required_modalities {
                let ms = m.as_str().to_string();
                if !modalities.contains(&ms) {
                    modalities.push(ms);
                }
            }
        }
    }
    if let Some(det) = args.hf_detail {
        let h = crate::facets::harvest_from_hf_detail(det);
        for f in h.facets {
            if !facets.contains(&f) {
                facets.push(f);
            }
        }
        for m in h.modalities {
            if !modalities.contains(&m) {
                modalities.push(m);
            }
        }
        if let Some(bm) = h.base_model {
            entry["base_model"] = json!(bm);
        }
    }
    if let Some(first_rel) = args.sha256_digests.keys().next() {
        crate::finder::media_lora::harvest_cached_gguf_facets(
            args.repo,
            first_rel,
            &mut facets,
            &mut modalities,
        );
    }
    if !facets.is_empty() {
        entry["facets"] = json!(facets);
    }
    if !modalities.is_empty() {
        entry["modalities"] = json!(modalities);
    }
    crate::finder::media_lora::apply_media_lora_registration_fields(
        &mut entry,
        args.runtime,
        args.adapter_of,
        args.lora_scale,
    );
    if let Some(pb) = args.params_b.filter(|&v| v > 0.0) {
        entry["params_b"] = json!((pb * 100.0).round() / 100.0);
    }
    if let Some(rev) = args.pinned_revision.filter(|s| !s.is_empty()) {
        entry["pinned_revision"] = json!(rev);
    }
    if !args.sha256_digests.is_empty() {
        entry["sha256_digests"] = json!(args.sha256_digests);
    }
    if let Some(lid) = args.license_id.filter(|s| !s.is_empty()) {
        entry["license_id"] = json!(lid);
    }
    let spec: ModelSpec = serde_json::from_value(entry.clone()).unwrap_or_default();
    entry["tier"] = json!(selector::infer_tier(args.name, &spec).as_str());
    if let Some(s) = args.slot {
        entry["pin"] = json!(s);
    }
    models.insert(args.name.to_string(), entry);
    save_config_with_backup(args.state_dir, cfg)
}

/// Ask a running gateway to reload its config. Returns the status line to print, or None
/// when there is nothing to say (no config). Never fails the caller.
pub async fn notify_gateway_msg(state_dir: &Path) -> Option<String> {
    let Ok(cfg) = Config::load(&state_dir.join("config.json")) else {
        return None;
    };
    if gateway_is_up(&cfg).await {
        let url = format!("{}/admin/reload", gateway_url(&cfg));
        Some(
            match http_client::post_json(&url, &admin_headers(&cfg), &json!({}), 5.0).await {
                Ok((_, res)) => format!("gateway:     reloaded ({res})"),
                Err(e) => {
                    format!("gateway:     reload failed ({e}); restart it to apply the change")
                }
            },
        )
    } else {
        Some(
            "note:        the gateway is not running; the next \"llm-use up\" picks this up".into(),
        )
    }
}

pub async fn notify_gateway(state_dir: &Path) {
    if let Some(line) = notify_gateway_msg(state_dir).await {
        println!("{line}");
    }
}

/// Best-effort: refresh the saved harness config after the model or tool list changed.
/// Returns the line to print, or None when there is nothing to say. Never fails.
pub fn sync_harness_msg(state_dir: &Path) -> Option<String> {
    let cfg = load_state_config(state_dir);
    match crate::harness::wire::sync_saved_harness(state_dir, &cfg, false) {
        Ok(Some(id)) => Some(format!("harness:     synced {id}")),
        Ok(None) => None,
        Err(e) => Some(format!("harness:     sync failed: {e}")),
    }
}

pub struct LogDownloadArgs<'a> {
    pub state_dir: &'a Path,
    pub name: &'a str,
    pub repo: &'a str,
    pub cap: &'a str,
    pub kind: &'a str,
    pub size_bytes: u64,
    pub quant: Option<&'a str>,
    pub agent: Option<&'a str>,
}

pub fn log_download(args: &LogDownloadArgs<'_>) {
    let rec = json!({
        "ts": clock::utc_now_iso(),
        "agent": args.agent.unwrap_or("unknown"),
        "name": args.name,
        "repo": args.repo,
        "capability": args.cap,
        "kind": args.kind,
        "size_gib": ((args.size_bytes as f64 / GIB) * 1000.0).round() / 1000.0,
        "quant": args.quant,
    });
    let _ = fs::create_dir_all(args.state_dir);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(args.state_dir.join("downloads.jsonl"))
    {
        use std::io::Write;
        let _ = writeln!(f, "{rec}");
    }
}

pub(crate) const DOWNLOADS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY,
    model TEXT NOT NULL,
    source TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'cancelled')),
    bytes_total INTEGER,
    bytes_done INTEGER,
    started_at TEXT,
    finished_at TEXT,
    error TEXT
);";

pub fn open_downloads_db(state_dir: &Path) -> Result<Connection, FindError> {
    let _ = fs::create_dir_all(state_dir);
    let conn = Connection::open(state_dir.join("locaility.db"))
        .map_err(|e| FindError::new(format!("cannot open locaility.db: {e}"), 2))?;
    conn.execute_batch(DOWNLOADS_SCHEMA)
        .map_err(|e| FindError::new(format!("downloads schema error: {e}"), 2))?;
    Ok(conn)
}

pub fn queue_pending(
    state_dir: &Path,
    model: &str,
    plan: &Value,
    bytes_total: u64,
) -> Result<(), FindError> {
    let conn = open_downloads_db(state_dir)?;
    conn.execute(
        "INSERT INTO downloads (model, source, state, bytes_total) VALUES (?1, ?2, 'pending', ?3)",
        rusqlite::params![
            model,
            serde_json::to_string(plan).unwrap_or_default(),
            bytes_total as i64
        ],
    )
    .map_err(|e| FindError::new(format!("cannot queue pending download: {e}"), 2))?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct PendingRow {
    pub id: i64,
    pub model: String,
    pub source: String,
    pub state: String,
    pub bytes_total: i64,
}

pub fn pending_rows(state_dir: &Path) -> Result<Vec<PendingRow>, FindError> {
    let conn = open_downloads_db(state_dir)?;
    let mut stmt = conn
        .prepare("SELECT id, model, source, state, COALESCE(bytes_total, 0) FROM downloads WHERE state IN ('pending', 'running') ORDER BY id")
        .map_err(|e| FindError::new(e.to_string(), 2))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(PendingRow {
                id: r.get(0)?,
                model: r.get(1)?,
                source: r.get(2)?,
                state: r.get(3)?,
                bytes_total: r.get(4)?,
            })
        })
        .map_err(|e| FindError::new(e.to_string(), 2))?;
    Ok(rows.filter_map(Result::ok).collect())
}

pub fn normalized_models_map(cfg: &Value) -> Vec<(String, Value)> {
    match cfg.get("models") {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|m| Some((m.get("name")?.as_str()?.to_string(), m.clone())))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn load_state_config(state_dir: &Path) -> Value {
    load_config_json(state_dir)
}
