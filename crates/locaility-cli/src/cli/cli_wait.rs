// crates/locaility-cli/src/cli/cli_wait.rs
//! `llm-use wait` (issue #34): block until a gateway event matches the
//! filter, or the timeout expires. Two modes: the default one-shot wait calls
//! GET /events/wait and exits 0 on a match or 124 on timeout; `--stream`
//! connects to GET /events (SSE) and prints every matching event's data
//! payload until the stream closes. `--on-event CMD` runs a shell command
//! per matched event with LOCAILITY_EVENT_JSON and LOCAILITY_EVENT_TYPE set.

use http_body_util::BodyExt;
use serde_json::Value;

use crate::cli_use;
use crate::config::Config;

/// Exit codes: 0 match (or stream closed), 124 wait timeout, 2 usage or
/// connection failure.
const EXIT_MATCH: i32 = 0;
const EXIT_TIMEOUT: i32 = 124;
const EXIT_ERROR: i32 = 2;
/// Server-side default wait timeout; the HTTP client adds slack on top.
const WAIT_TIMEOUT_DEFAULT: f64 = 60.0;
/// Extra seconds the HTTP client waits past the server-side wait timeout so
/// the server's JSON reply always arrives before the client gives up.
const HTTP_SLACK: f64 = 10.0;

/// Everything `llm-use wait` accepts. `slot` arrives pre-extracted from
/// cli_use::run (which pulls --slot out before command dispatch).
pub(crate) struct WaitArgs {
    pub(crate) types: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) slot: Option<String>,
    pub(crate) node: Option<String>,
    pub(crate) task: Option<String>,
    pub(crate) timeout: Option<f64>,
    pub(crate) since: Option<u64>,
    pub(crate) immediate: bool,
    pub(crate) stream: bool,
    pub(crate) json: bool,
    pub(crate) on_event: Option<String>,
}

/// Parse wait arguments. Reuses cli_use::take_opt so flag extraction stays in
/// one place; every --for occurrence is collected into the types list.
pub(crate) fn parse_args(argv: &[String], slot: Option<String>) -> Result<WaitArgs, String> {
    let mut argv = argv.to_vec();
    let mut args = WaitArgs {
        types: Vec::new(),
        model: None,
        slot,
        node: None,
        task: None,
        timeout: None,
        since: None,
        immediate: true,
        stream: false,
        json: false,
        on_event: None,
    };
    loop {
        match cli_use::take_opt(&mut argv, "--for") {
            Ok(Some(v)) => args.types.push(v),
            Ok(None) => break,
            Err(e) => return Err(e),
        }
    }
    for (flag, target) in [
        ("--model", &mut args.model),
        ("--node", &mut args.node),
        ("--task", &mut args.task),
    ] {
        *target = cli_use::take_opt(&mut argv, flag)?;
    }
    // --slot is normally consumed by cli_use::run before dispatch; accept it
    // here too so a direct call (tests) keeps working.
    match cli_use::take_opt(&mut argv, "--slot") {
        Ok(Some(v)) => args.slot = Some(v),
        Ok(None) => {}
        Err(e) => return Err(e),
    }
    match cli_use::take_opt(&mut argv, "--timeout") {
        Ok(Some(v)) => {
            args.timeout = Some(
                v.parse()
                    .map_err(|_| format!("--timeout needs a number, got {v}"))?,
            )
        }
        Ok(None) => {}
        Err(e) => return Err(e),
    }
    match cli_use::take_opt(&mut argv, "--since") {
        Ok(Some(v)) => {
            args.since = Some(
                v.parse()
                    .map_err(|_| format!("--since needs a sequence number, got {v}"))?,
            )
        }
        Ok(None) => {}
        Err(e) => return Err(e),
    }
    args.on_event = cli_use::take_opt(&mut argv, "--on-event")?;
    for flag in argv {
        match flag.as_str() {
            "--no-immediate" => args.immediate = false,
            "--stream" => args.stream = true,
            "--json" => args.json = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

/// Build the shared query string for /events and /events/wait. Values are
/// percent-encoded; `wait` adds the timeout_s and immediate parameters.
fn build_query(args: &WaitArgs, wait: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !args.types.is_empty() {
        parts.push(format!(
            "types={}",
            crate::http_client::url_encode_component(&args.types.join(","))
        ));
    }
    for (key, val) in [
        ("model", &args.model),
        ("slot", &args.slot),
        ("node", &args.node),
        ("task_id", &args.task),
    ] {
        if let Some(v) = val {
            parts.push(format!(
                "{key}={}",
                crate::http_client::url_encode_component(v)
            ));
        }
    }
    if let Some(seq) = args.since {
        parts.push(format!("since={seq}"));
    }
    if wait {
        let timeout = args.timeout.unwrap_or(WAIT_TIMEOUT_DEFAULT);
        parts.push(format!("timeout_s={timeout}"));
        parts.push(format!("immediate={}", args.immediate));
    }
    parts.join("&")
}

/// Run the --on-event shell command with the event payload and type exported.
fn run_on_event(cmd: &str, event: &Value) {
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    #[cfg(unix)]
    let mut command = {
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    #[cfg(windows)]
    let mut command = {
        let mut c = std::process::Command::new("cmd");
        use std::os::windows::process::CommandExt;
        c.arg("/C").raw_arg(format!("\"{cmd}\""));
        c
    };
    command
        .env("LOCAILITY_EVENT_JSON", event.to_string())
        .env("LOCAILITY_EVENT_TYPE", event_type);
    if let Err(e) = command.status() {
        eprintln!("llm-use wait: on-event command failed: {e}");
    }
}

/// One-shot wait: GET /events/wait, print the outcome, run --on-event on a
/// match. Exit 0 matched, 124 timed out, 2 transport or server error.
async fn wait_once(args: &WaitArgs, cfg: &Config) -> i32 {
    let timeout = args.timeout.unwrap_or(WAIT_TIMEOUT_DEFAULT);
    let url = format!(
        "{}/events/wait?{}",
        cli_use::gateway_url(cfg),
        build_query(args, true)
    );
    let (status, body) = match crate::http_client::get_json(
        &url,
        &cli_use::admin_headers(cfg),
        timeout + HTTP_SLACK,
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("llm-use wait: {e}");
            return EXIT_ERROR;
        }
    };
    if !(200..300).contains(&status) {
        eprintln!("llm-use wait: gateway returned {status}: {body}");
        return EXIT_ERROR;
    }
    if args.json {
        println!("{body}");
    }
    if body.get("matched").and_then(Value::as_bool) == Some(true) {
        let event = body.get("event").cloned().unwrap_or(Value::Null);
        if !args.json {
            println!(
                "matched {} (seq {})",
                event.get("type").and_then(Value::as_str).unwrap_or("?"),
                event.get("seq").and_then(Value::as_u64).unwrap_or(0),
            );
        }
        if let Some(cmd) = &args.on_event {
            run_on_event(cmd, &event);
        }
        return EXIT_MATCH;
    }
    if !args.json {
        println!(
            "timeout: no matching event (last seq {})",
            body.get("seq").and_then(Value::as_u64).unwrap_or(0),
        );
    }
    EXIT_TIMEOUT
}

/// Stream wait: GET /events (SSE), print each event's data payload, run
/// --on-event per event. Runs until the stream closes or the client is
/// interrupted. Filters ride as query parameters like the one-shot wait.
async fn wait_stream(args: &WaitArgs, cfg: &Config) -> i32 {
    let url = format!(
        "{}/events?{}",
        cli_use::gateway_url(cfg),
        build_query(args, false)
    );
    let mut builder = hyper::http::Request::builder()
        .method(hyper::http::Method::GET)
        .uri(&url)
        .header("accept", "text/event-stream");
    for (name, value) in cli_use::admin_headers(cfg) {
        builder = builder.header(name, value);
    }
    // GET with an empty buffered body: the shared client type fixes the body
    // shape (Full<Bytes>), so an empty buffer is the standard empty request.
    let req = match builder.body(http_body_util::Full::new(bytes::Bytes::new())) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("llm-use wait: {e}");
            return EXIT_ERROR;
        }
    };
    let client = crate::state::build_backend_client();
    let resp = match client.request(req).await {
        Ok(resp) => resp,
        Err(e) => {
            eprintln!("llm-use wait: {e}");
            return EXIT_ERROR;
        }
    };
    if resp.status() != hyper::http::StatusCode::OK {
        eprintln!("llm-use wait: gateway returned {}", resp.status());
        return EXIT_ERROR;
    }
    let mut body = resp.into_body();
    let mut buf = String::new();
    while let Some(frame) = body.frame().await {
        let chunk = match frame {
            Ok(f) => match f.into_data() {
                Ok(d) => d,
                Err(_) => continue,
            },
            Err(e) => {
                eprintln!("llm-use wait: stream error: {e}");
                return EXIT_ERROR;
            }
        };
        buf.push_str(&String::from_utf8_lossy(&chunk));
        // SSE frames end at a blank line; keep the partial tail buffered.
        while let Some(pos) = buf.find("\n\n") {
            let frame: String = buf.drain(..pos + 2).collect();
            handle_sse_frame(&frame, args);
        }
    }
    EXIT_MATCH
}

/// Parse one SSE frame: collect the `data:` payload and the `event:` type,
/// print the payload, and fire --on-event. Keepalive comments are skipped.
fn handle_sse_frame(frame: &str, args: &WaitArgs) {
    let mut data = String::new();
    let mut event_type = String::new();
    for line in frame.lines() {
        if let Some(payload) = line.strip_prefix("data: ") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(payload);
        } else if let Some(name) = line.strip_prefix("event: ") {
            event_type = name.to_string();
        }
    }
    if data.is_empty() {
        return;
    }
    println!("{data}");
    let mut event: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    if !event_type.is_empty() {
        if let Some(obj) = event.as_object_mut() {
            obj.insert("type".to_string(), Value::String(event_type));
        }
    }
    if let Some(cmd) = &args.on_event {
        run_on_event(cmd, &event);
    }
}

/// Entry point for `llm-use wait`. `slot` is the --slot value cli_use::run
/// already extracted (None when the flag was absent).
pub async fn cmd_wait(argv: &[String], cfg: &Config, slot: Option<String>) -> i32 {
    let args = match parse_args(argv, slot) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("llm-use wait: {e}");
            return EXIT_ERROR;
        }
    };
    if args.stream {
        wait_stream(&args, cfg).await
    } else {
        wait_once(&args, cfg).await
    }
}
