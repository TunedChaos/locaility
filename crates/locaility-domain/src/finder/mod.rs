// crates/locaility-domain/src/finder/mod.rs
//! Native Rust `llm-find`: workload discovery, memory estimation, Hugging Face search,
//! download safety guards, and model registration.

pub mod actions;
pub mod challengers;
pub mod challengers_intel;
pub mod commands;
pub mod commands_write;
pub mod estimate;
pub mod fit_tiers;
pub mod get;
pub mod gguf_header;
pub mod harvest_cmd;
pub mod hf;
pub mod hf_rank;
pub mod media_lora;
pub mod pooled;
pub mod prune;
pub mod prune_facets;
pub mod prune_scorecard;
pub mod remote;
pub mod tool_recipe;
pub mod tool_repair;
pub mod trust;

use std::path::PathBuf;

pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
pub const USER_AGENT: &str = "llm-find/2";
pub const HTTP_TIMEOUT: f64 = 20.0;
pub const MIN_WEIGHT_BYTES: u64 = 50 * 1024 * 1024;
pub const DEFAULT_QUIET_HOURS: &str = "02:00-08:00";
pub const DEFAULT_LARGE_GIB: f64 = 5.0;
pub const DEFAULT_DISK_MARGIN_GIB: f64 = 30.0;

pub const W_FIT: f64 = 0.40;
pub const W_CAP: f64 = 0.30;
pub const W_REC: f64 = 0.20;
pub const W_POP: f64 = 0.10;

pub const QUANT_PREF: &[&str] = &[
    "Q4_K_M",
    "UD-Q4_K_XL",
    "IQ4_XS",
    "Q4_K_S",
    "Q5_K_M",
    "UD-Q5_K_XL",
    "Q6_K",
    "Q8_0",
    "Q3_K_M",
];

pub const WEIGHT_EXT: &[&str] = &[".safetensors", ".gguf"];

pub const SMALL_SUFFIXES: &[&str] = &[".json", ".txt", ".model", ".md"];

const USAGE: &str = "llm-find: workload-based model finder and downloader.

  llm-find status [--json]                     machine budgets, slots, download state
  llm-find installed [--json]                 configured models and tools, installed or not
  llm-find caps [--json]                      capability catalog and who covers it
  llm-find fit [MODEL_OR_REPO] [--weight-gib X] [--moe TOTAL:USED] [--json]
  llm-find harvest [MODEL] [--apply] [--remote] [--json]
  llm-find need <words...> [--node N] [--limit N] [--all] [--json] [--gated] [--max-gb X] [--explain]
  llm-find challengers [--role ROLE] [--source all|hf|ollama|leaderboard|openrouter] [--node N] [--limit N] [--max-gb X] [--json]
  llm-find get <repo> --capability CAP [--node N] [--quant Q] [--name N] [--ctx N] [--slot S]
             [--runtime RT] [--adapter-of BASE] [--lora-scale F]
             [--revision SHA] [--allow-unverified-org] [--agent A] [--download] [--now]
             [--schedule] [--reinstall-venv] [--json] [--max-gb X] [--include GLOB] [--pip PKGS] [--python VER] [--run CMD]
  llm-find repair-tools [--tool NAME] [--force] [--dry-run] [--yes] [--json]
  llm-find prune [--days N] [--min-requests N] [--apply] [--yes] [--force] [--json]
  llm-find remove NAME [--yes]                remove an entry llm-find added
  llm-find pending [--json]                   queued downloads
  llm-find run-pending [--force] [--json]     run the oldest pending download";

#[derive(Debug, Clone)]
pub struct FindError {
    pub msg: String,
    pub code: i32,
}

impl FindError {
    pub fn new(msg: impl Into<String>, code: i32) -> Self {
        Self {
            msg: msg.into(),
            code,
        }
    }
}

pub fn fmt_gib(x: f64) -> String {
    format!("{x:.1}")
}

pub async fn run(argv: Vec<String>, state_dir: PathBuf) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let res = match argv[0].as_str() {
        "status" => commands::cmd_status(&argv[1..], &state_dir),
        "installed" => commands::cmd_installed(&argv[1..], &state_dir),
        "caps" => commands::cmd_caps(&argv[1..], &state_dir),
        "fit" => fit_tiers::cmd_fit(&argv[1..], &state_dir),
        "harvest" => harvest_cmd::cmd_harvest(&argv[1..], &state_dir).await,
        "need" => commands::cmd_need(&argv[1..], &state_dir).await,
        "challengers" => challengers::cmd_challengers(&argv[1..], &state_dir).await,
        "get" => commands_write::cmd_get(&argv[1..], &state_dir).await,
        "repair-tools" => tool_repair::cmd_repair_tools(&argv[1..], &state_dir),
        "prune" => prune::cmd_prune(&argv[1..], &state_dir),
        "remove" => commands_write::cmd_remove(&argv[1..], &state_dir).await,
        "pending" => commands_write::cmd_pending(&argv[1..], &state_dir),
        "run-pending" => commands_write::cmd_run_pending(&argv[1..], &state_dir),
        other => Err(FindError::new(
            format!("unknown subcommand '{other}' (see: llm-find --help)"),
            2,
        )),
    };
    match res {
        Ok(code) => code,
        Err(e) => {
            eprintln!("llm-find: {}", e.msg);
            e.code
        }
    }
}
