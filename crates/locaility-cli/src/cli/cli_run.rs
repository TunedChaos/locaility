// crates/locaility-cli/src/cli/cli_run.rs
//! `llm-use run`: unload local models (unless `--keep-loaded`), run a build or
//! test command niced while capturing combined output to a log file, emit
//! optional JSON or push completion callbacks (`--notify-url`, `--on-done`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt as _;

use serde::Serialize;
use serde_json::{json, Value};

use crate::http_client;
use crate::runtime;

const RUN_USAGE: &str = "llm-use run: run a resource-intensive command with models unloaded and logs captured.

  llm-use run [--log PATH] [--keep-loaded] [--nice N] [--tail N]
              [--json] [--errors-only] [--notify-url URL]
              [--notify-token-env VAR] [--notify-include-tail] [--on-done CMD]
              -- COMMAND [ARGS...]

Options:
  --log PATH              log file path (default: <state-dir>/logs/last-run.log)
  --keep-loaded           keep loaded models warm instead of unloading first
  --nice N                nice priority on Unix (default: 10; 0 disables nice)
  --tail N                tail lines in failure output / JSON (default: 40; 0 disables)
  --json                  print completion summary JSON to stdout
  --errors-only           on failure, print only sliced error lines (Rust,
                          Python, TS/JS, Go, C/C++, test failures) and add
                          \"error_slice\" to the JSON instead of the raw tail
  --notify-url URL        POST completion JSON to this webhook URL when
                          finished; the body carries the command and metadata
                          only (log tail only with --notify-include-tail)
  --notify-token-env VAR  env var holding bearer token for --notify-url (default: LOCAILITY_NOTIFY_TOKEN)
  --notify-include-tail   include the log tail in the --notify-url body
  --on-done CMD           shell command run on completion (receives JSON on stdin + LOCAILITY_* env)
  -h, --help              show this help";

const DEFAULT_TAIL: usize = 40;
const DEFAULT_TOKEN_ENV: &str = "LOCAILITY_NOTIFY_TOKEN";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOpts {
    pub log_path: PathBuf,
    pub keep_loaded: bool,
    pub nice: i32,
    pub tail: usize,
    pub json: bool,
    /// On failure, slice error lines out of the log instead of showing the
    /// raw tail, and include them as "error_slice" in the JSON.
    pub errors_only: bool,
    pub notify_url: Option<String>,
    pub notify_token_env: String,
    /// Include the log tail in the --notify-url webhook body. The tail always
    /// stays in --json output and the --on-done stdin payload.
    pub notify_include_tail: bool,
    pub on_done: Option<String>,
    pub cwd: Option<PathBuf>,
    pub cmd: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub status: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub log: String,
    pub lines: usize,
    pub tail: Vec<String>,
    pub unloaded: bool,
    pub command: Vec<String>,
    /// Error-only view of the log; present only with --errors-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_slice: Option<Vec<String>>,
}

pub fn default_log_path(state_dir: &Path) -> PathBuf {
    state_dir.join("logs").join("last-run.log")
}

pub fn default_token_env() -> String {
    DEFAULT_TOKEN_ENV.to_string()
}

pub fn parse_run_args(argv: &[String], state_dir: &Path) -> Result<Option<RunOpts>, String> {
    let mut opts = RunOpts {
        log_path: default_log_path(state_dir),
        keep_loaded: false,
        nice: 10,
        tail: DEFAULT_TAIL,
        json: false,
        errors_only: false,
        notify_url: None,
        notify_token_env: default_token_env(),
        notify_include_tail: false,
        on_done: None,
        cwd: None,
        cmd: Vec::new(),
    };
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            opts.cmd = argv[i + 1..].to_vec();
            break;
        }
        if matches!(a, "-h" | "--help") {
            return Ok(None);
        }
        if !a.starts_with('-') {
            opts.cmd = argv[i..].to_vec();
            break;
        }
        match a {
            "--keep-loaded" => opts.keep_loaded = true,
            "--json" => opts.json = true,
            "--errors-only" => opts.errors_only = true,
            "--notify-include-tail" => opts.notify_include_tail = true,
            "--log" => {
                i += 1;
                let p = argv.get(i).ok_or("--log needs a value")?;
                opts.log_path = runtime::expand_home(p);
            }
            "--nice" => {
                i += 1;
                opts.nice = argv
                    .get(i)
                    .ok_or("--nice needs a value")?
                    .parse()
                    .map_err(|_| "--nice must be an integer")?;
            }
            "--tail" => {
                i += 1;
                opts.tail = argv
                    .get(i)
                    .ok_or("--tail needs a value")?
                    .parse()
                    .map_err(|_| "--tail must be a non-negative integer")?;
            }
            "--notify-url" => {
                i += 1;
                let u = argv.get(i).ok_or("--notify-url needs a value")?;
                opts.notify_url = Some(u.clone());
            }
            "--notify-token-env" => {
                i += 1;
                let v = argv.get(i).ok_or("--notify-token-env needs a value")?;
                opts.notify_token_env = v.clone();
            }
            "--on-done" => {
                i += 1;
                let c = argv.get(i).ok_or("--on-done needs a value")?;
                opts.on_done = Some(c.clone());
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    if opts.cmd.is_empty() {
        return Err("missing command after 'run' (example: llm-use run -- cargo build)".into());
    }
    Ok(Some(opts))
}

pub async fn execute_run(
    opts: &RunOpts,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Result<RunResult, (i32, String)> {
    let unloaded = if !opts.keep_loaded {
        crate::cli_run_unload::drain_and_unload_local_for_run(state_dir).await
    } else {
        false
    };
    if let Some(parent) = opts.log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| (5, format!("cannot create log dir: {e}")))?;
    }
    let log_out = File::create(&opts.log_path)
        .map_err(|e| (5, format!("cannot write {}: {e}", opts.log_path.display())))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| (5, format!("cannot clone log handle: {e}")))?;

    let (prog, rest) = (&opts.cmd[0], &opts.cmd[1..]);
    let mut cmd = if opts.nice > 0 && runtime::which("nice").is_some() {
        let mut c = tokio::process::Command::new("nice");
        c.arg("-n").arg(opts.nice.to_string()).arg(prog).args(rest);
        c
    } else {
        let mut c = tokio::process::Command::new(prog);
        c.args(rest);
        c
    };
    if let Some(ref dir) = opts.cwd {
        cmd.current_dir(dir);
    }
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
        "GIT_QUARANTINE_PATH",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("LOCAILITY_IN_RUN", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

    let t0 = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| (127, format!("failed to start {prog}: {e}")))?;

    let status = if let Some(tx) = progress_tx {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.tick().await;
        loop {
            tokio::select! {
                res = child.wait() => break res.map_err(|e| (1, format!("wait error: {e}")))?,
                _ = tick.tick() => {
                    let _ = tx.send(t0.elapsed().as_secs());
                }
            }
        }
    } else {
        child
            .wait()
            .await
            .map_err(|e| (1, format!("wait error: {e}")))?
    };

    let duration_ms = t0.elapsed().as_millis() as u64;
    let exit_code = status.code().unwrap_or(1);
    if let Some(eff_cwd) = opts.cwd.clone().or_else(|| std::env::current_dir().ok()) {
        crate::verify_receipt::record_run_receipt(state_dir, &eff_cwd, &opts.cmd, exit_code);
    }
    let text = fs::read_to_string(&opts.log_path).unwrap_or_default();
    let lines_vec: Vec<&str> = text.lines().collect();
    let tail_start = lines_vec.len().saturating_sub(opts.tail);
    let tail = if opts.tail > 0 {
        lines_vec[tail_start..]
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        Vec::new()
    };

    Ok(RunResult {
        status: if exit_code == 0 {
            "ok".into()
        } else {
            "failed".into()
        },
        exit_code,
        duration_ms,
        log: opts.log_path.to_string_lossy().into_owned(),
        lines: lines_vec.len(),
        tail,
        unloaded,
        command: opts.cmd.clone(),
        error_slice: opts
            .errors_only
            .then(|| crate::error_slice::extract_errors(&text)),
    })
}

pub async fn fire_callbacks(opts: &RunOpts, res: &RunResult) {
    let payload: Value = serde_json::to_value(res).unwrap_or_else(|_| json!({}));
    if let Some(url) = opts.notify_url.as_deref() {
        let mut webhook_payload = payload.clone();
        if !opts.notify_include_tail {
            if let Some(obj) = webhook_payload.as_object_mut() {
                obj.insert("tail".to_string(), json!([]));
            }
        }
        let hdrs = http_client::bearer_headers(&opts.notify_token_env);
        match http_client::post_webhook(url, &hdrs, &webhook_payload, 15.0).await {
            Ok(code) if code < 400 => {}
            Ok(code) => eprintln!("llm-use: notify webhook {url} returned HTTP {code}"),
            Err(e) => eprintln!("llm-use: notify webhook {url} error: {e}"),
        }
    }
    if let Some(hook) = opts.on_done.as_deref() {
        #[cfg(unix)]
        let mut c = {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c").arg(hook);
            cmd
        };
        #[cfg(windows)]
        let mut c = {
            let mut cmd = std::process::Command::new("cmd");
            cmd.arg("/C").raw_arg(format!("\"{hook}\""));
            cmd
        };
        c.env("LOCAILITY_EXIT_CODE", res.exit_code.to_string())
            .env("LOCAILITY_STATUS", &res.status)
            .env("LOCAILITY_LOG", &res.log)
            .env("LOCAILITY_DURATION_MS", res.duration_ms.to_string())
            .env("LOCAILITY_LINES", res.lines.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        match c.spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let line = format!("{payload}\n");
                    let _ = stdin.write_all(line.as_bytes());
                }
                if let Ok(st) = child.wait() {
                    if !st.success() {
                        eprintln!("llm-use: --on-done hook exited {}", st);
                    }
                }
            }
            Err(e) => eprintln!("llm-use: --on-done hook failed to start: {e}"),
        }
    }
}

pub async fn cmd_run(argv: &[String], state_dir: &Path) -> i32 {
    cmd_run_in_dir(argv, state_dir, None).await
}

pub async fn cmd_run_in_dir(argv: &[String], state_dir: &Path, cwd: Option<PathBuf>) -> i32 {
    let mut opts = match parse_run_args(argv, state_dir) {
        Ok(Some(o)) => o,
        Ok(None) => {
            println!("{RUN_USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    if opts.cwd.is_none() {
        opts.cwd = cwd;
    }
    let res = match execute_run(&opts, state_dir, None).await {
        Ok(r) => r,
        Err((code, msg)) => {
            eprintln!("llm-use: {msg}");
            return code;
        }
    };
    fire_callbacks(&opts, &res).await;
    if opts.json {
        println!("{}", serde_json::to_string(&res).unwrap_or_default());
    } else {
        eprintln!(
            "llm-use: command exited {} in {:.1}s (log: {}, {} lines)",
            res.exit_code,
            res.duration_ms as f64 / 1000.0,
            res.log,
            res.lines
        );
        if res.exit_code != 0 {
            match (&opts.errors_only, res.error_slice.as_deref()) {
                (true, Some(slice)) if !slice.is_empty() => {
                    eprintln!("--- error lines from {} ---", res.log);
                    for line in slice {
                        eprintln!("{line}");
                    }
                }
                _ if !res.tail.is_empty() => {
                    eprintln!("--- last {} lines of {} ---", res.tail.len(), res.log);
                    for line in &res.tail {
                        eprintln!("{line}");
                    }
                }
                _ => {}
            }
        }
    }
    res.exit_code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_run_flags_and_preserves_child_args() {
        let argv: Vec<String> = [
            "--keep-loaded",
            "--json",
            "--errors-only",
            "--nice",
            "0",
            "--tail",
            "15",
            "--log",
            "/tmp/custom.log",
            "--notify-url",
            "http://example.invalid/hook",
            "--notify-token-env",
            "MY_TOK",
            "--notify-include-tail",
            "--on-done",
            "true",
            "--",
            "mycmd",
            "--slot",
            "slot1",
            "--allow-download",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let opts = parse_run_args(&argv, Path::new("/tmp/st"))
            .unwrap()
            .unwrap();
        assert!(opts.keep_loaded);
        assert!(opts.json);
        assert!(opts.errors_only);
        assert_eq!(opts.nice, 0);
        assert_eq!(opts.tail, 15);
        assert_eq!(opts.log_path, PathBuf::from("/tmp/custom.log"));
        assert_eq!(
            opts.notify_url.as_deref(),
            Some("http://example.invalid/hook")
        );
        assert_eq!(opts.notify_token_env, "MY_TOK");
        assert!(opts.notify_include_tail);
        assert_eq!(opts.on_done.as_deref(), Some("true"));
        assert_eq!(
            opts.cmd,
            vec!["mycmd", "--slot", "slot1", "--allow-download"]
        );
    }

    #[test]
    fn notify_include_tail_defaults_false() {
        let argv: Vec<String> = ["--keep-loaded", "--", "mycmd"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let opts = parse_run_args(&argv, Path::new("/tmp/st"))
            .unwrap()
            .unwrap();
        assert!(!opts.notify_include_tail);
    }

    #[test]
    fn executes_command_captures_log_and_fires_on_done() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-rust-run-test");
        let log_path = dir.join("nested").join("build.log");
        let marker = dir.join("hook.json");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        #[cfg(unix)]
        let ok_cmd = [
            "sh",
            "-c",
            "echo out_line:$LOCAILITY_IN_RUN; echo err_line >&2",
        ];
        #[cfg(windows)]
        let ok_cmd = [
            "cmd",
            "/C",
            "echo out_line:%LOCAILITY_IN_RUN% & echo err_line 1>&2",
        ];
        #[cfg(unix)]
        let hook_cmd = format!("cat > \"{}\"", marker.display());
        #[cfg(windows)]
        let hook_cmd = format!("findstr /r \"^\" > \"{}\"", marker.display());

        let mut args: Vec<String> = vec![
            "--keep-loaded".into(),
            "--nice".into(),
            "0".into(),
            "--json".into(),
            "--log".into(),
            log_path.to_string_lossy().into_owned(),
            "--on-done".into(),
            hook_cmd,
            "--".into(),
        ];
        args.extend(ok_cmd.iter().map(|s| (*s).to_string()));
        let code = rt.block_on(cmd_run(&args, &dir));
        assert_eq!(code, 0);
        let saved = fs::read_to_string(&log_path).unwrap();
        assert!(saved.contains("out_line:1"));
        assert!(saved.contains("err_line"));
        let hook_json: Value = serde_json::from_str(&fs::read_to_string(&marker).unwrap()).unwrap();
        assert_eq!(hook_json["exit_code"], 0);
        assert_eq!(hook_json["status"], "ok");

        #[cfg(unix)]
        let fail_cmd = ["sh", "-c", "echo fail_line >&2; exit 7"];
        #[cfg(windows)]
        let fail_cmd = ["cmd", "/C", "echo fail_line 1>&2 & exit /b 7"];
        let mut fail_args: Vec<String> = vec![
            "--keep-loaded".into(),
            "--nice".into(),
            "0".into(),
            "--tail".into(),
            "5".into(),
            "--log".into(),
            log_path.to_string_lossy().into_owned(),
            "--".into(),
        ];
        fail_args.extend(fail_cmd.iter().map(|s| (*s).to_string()));
        assert_eq!(rt.block_on(cmd_run(&fail_args, &dir)), 7);
        assert!(fs::read_to_string(&log_path).unwrap().contains("fail_line"));
        let _ = fs::remove_dir_all(&dir);
    }
}
