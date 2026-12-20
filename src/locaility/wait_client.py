# src/locaility/wait_client.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Event-wait client for `llm-use wait` (issue #34): the one-shot
GET /events/wait barrier and the GET /events SSE stream follow, mirroring
gateway/src/cli_wait.rs. Python 3.9 stdlib only."""

import json
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

from . import gwclient, paths
from .runtime import RuntimeFailure

WAIT_USAGE = """llm-use wait: block until a gateway event matches a filter (issue #34).

  llm-use wait [--for open|idle|ready|drained|done|failed|<types>]...
               [--model NAME] [--slot NAME] [--node NAME] [--task TASK_ID]
               [--timeout SECS] [--since SEQ] [--no-immediate] [--stream]
               [--json] [--on-event CMD]

Options:
  --for TYPE          event type or alias to wait for (repeatable; comma-separated ok)
  --model NAME        only events for this model
  --slot NAME         only events for this slot
  --node NAME         only events for this node
  --task TASK_ID      only events for this task
  --timeout SECS      server-side wait timeout (default 60; clamped server-side)
  --since SEQ         only events after this sequence number
  --no-immediate      skip the immediate ring-buffer check and wait for a new event
  --stream            follow GET /events (SSE) and print each event until the stream closes
  --json              print the raw event/wait JSON payload
  --on-event CMD      shell command run per matched event; receives LOCAILITY_EVENT_JSON
                      and LOCAILITY_EVENT_TYPE
  -h, --help          show this help

Default mode calls GET /events/wait once and exits 0 on a match or 124 on timeout.
--stream mode connects to GET /events and prints each event as it arrives.
Exit codes: 0 match or stream closed, 124 wait timeout, 2 usage or connection error.
"""

# Server-side default and maximum /events/wait timeouts, and the extra seconds
# the HTTP client waits past the server-side wait so the JSON reply always lands.
WAIT_TIMEOUT_DEFAULT = 60.0
WAIT_TIMEOUT_MAX = 300.0
WAIT_HTTP_SLACK = 10.0
# Per-read timeout for the SSE stream; the gateway emits a keepalive every 30s.
STREAM_READ_TIMEOUT = 40.0


def log(msg):
    print("llm-use: " + msg, file=sys.stderr)


def take_opt(argv, name):
    if name in argv:
        i = argv.index(name)
        if i + 1 >= len(argv):
            raise RuntimeFailure("%s needs a value" % name, 2)
        val = argv[i + 1]
        del argv[i:i + 2]
        return val
    return None


def parse_wait_args(argv):
    """Parse options for `llm-use wait`; returns None on --help, else an options dict.
    Mirrors parse_args in gateway/src/cli_wait.rs."""
    opts = {
        "types": [], "model": None, "slot": None, "node": None, "task": None,
        "timeout": WAIT_TIMEOUT_DEFAULT, "since": None, "immediate": True,
        "stream": False, "json": False, "on_event": None,
    }
    argv = list(argv)
    # --slot is consumed by main() for the other commands, but wait parses it
    # here too so a direct call keeps working (mirrors cli_wait.rs).
    slot = take_opt(argv, "--slot")
    if slot is not None:
        opts["slot"] = slot
    # --for is repeatable and each value may be comma-separated.
    while True:
        val = take_opt(argv, "--for")
        if val is None:
            break
        for part in val.split(","):
            part = part.strip()
            if part:
                opts["types"].append(part)
    for flag, key in (("--model", "model"), ("--node", "node"), ("--task", "task"),
                      ("--on-event", "on_event")):
        val = take_opt(argv, flag)
        if val is not None:
            opts[key] = val
    val = take_opt(argv, "--timeout")
    if val is not None:
        try:
            opts["timeout"] = float(val)
        except ValueError:
            raise RuntimeFailure("--timeout needs a number, got %s" % val, 2)
    val = take_opt(argv, "--since")
    if val is not None:
        try:
            opts["since"] = int(val)
        except ValueError:
            raise RuntimeFailure("--since needs a sequence number, got %s" % val, 2)
    for a in list(argv):
        argv.remove(a)
        if a == "--no-immediate":
            opts["immediate"] = False
        elif a == "--stream":
            opts["stream"] = True
        elif a == "--json":
            opts["json"] = True
        elif a in ("-h", "--help"):
            return None
        else:
            raise RuntimeFailure("unknown argument: %s" % a, 2)
    return opts


def wait_query(opts, wait):
    """Build the shared query string for /events and /events/wait. Values are
    percent-encoded; a wait adds timeout_s and immediate. Mirrors build_query."""
    parts = []
    if opts["types"]:
        parts.append("types=" + urllib.parse.quote(",".join(opts["types"])))
    for key in ("model", "slot", "node"):
        if opts[key]:
            parts.append("%s=%s" % (key, urllib.parse.quote(str(opts[key]))))
    if opts["task"]:
        parts.append("task_id=" + urllib.parse.quote(str(opts["task"])))
    if opts["since"] is not None:
        parts.append("since=%d" % opts["since"])
    if wait:
        timeout = opts["timeout"] if opts["timeout"] is not None else WAIT_TIMEOUT_DEFAULT
        parts.append("timeout_s=%s" % timeout)
        parts.append("immediate=%s" % ("true" if opts["immediate"] else "false"))
    return "&".join(parts)


def run_on_event(cmd, event):
    """Run --on-event CMD with the event payload and type exported. Never raises."""
    env = dict(os.environ)
    env["LOCAILITY_EVENT_JSON"] = json.dumps(event)
    env["LOCAILITY_EVENT_TYPE"] = str(event.get("type") or "")
    try:
        proc = subprocess.run(cmd, shell=True, env=env, stdout=subprocess.DEVNULL)
        if proc.returncode != 0:
            log("--on-event command exited %d" % proc.returncode)
    except Exception as e:
        log("--on-event command failed: %s" % e)


def wait_once(cfg, opts):
    """One-shot wait: GET /events/wait, print the outcome, run --on-event on a
    match. Returns 0 matched, 124 timed out, 2 transport or server error."""
    path = "/events/wait"
    query = wait_query(opts, wait=True)
    if query:
        path += "?" + query
    timeout = opts["timeout"] if opts["timeout"] is not None else WAIT_TIMEOUT_DEFAULT
    try:
        payload = gwclient.request(cfg, path, timeout=timeout + WAIT_HTTP_SLACK)
    except urllib.error.HTTPError as e:
        # Any non-success status is a usage or server-side error: exit 2.
        e.close()
        log("gateway: HTTP %d" % e.code)
        return 2
    except (urllib.error.URLError, OSError, ValueError) as e:
        log("gateway: %s" % e)
        return 2
    if opts["json"]:
        print(json.dumps(payload))
    event = payload.get("event") or {}
    if payload.get("matched"):
        if not opts["json"]:
            print("matched %s (seq %s)" % (event.get("type", "?"), event.get("seq", 0)))
        if opts["on_event"]:
            run_on_event(opts["on_event"], event)
        return 0
    if not opts["json"]:
        print("timeout: no matching event (last seq %s)" % payload.get("seq", 0))
    return 124


def handle_sse_frame(frame, opts):
    """Print one SSE frame's data payload and fire --on-event. Keepalive
    comments and frames without data are skipped."""
    data_lines = []
    for line in frame.splitlines():
        if line.startswith("data:"):
            payload = line[5:]
            if payload.startswith(" "):
                payload = payload[1:]
            data_lines.append(payload)
    if not data_lines:
        return
    data = "\n".join(data_lines)
    print(data)
    if opts["on_event"]:
        try:
            event = json.loads(data)
        except ValueError:
            event = {"type": "", "raw": data}
        run_on_event(opts["on_event"], event)


def wait_stream(cfg, opts):
    """Stream wait: GET /events (SSE), print each event's data payload, run
    --on-event per event, until the stream closes or the client is interrupted."""
    url = gwclient.url(cfg) + "/events"
    query = wait_query(opts, wait=False)
    if query:
        url += "?" + query
    req = urllib.request.Request(url, headers=gwclient.headers(cfg, {"Accept": "text/event-stream"}))
    try:
        resp = urllib.request.urlopen(req, timeout=STREAM_READ_TIMEOUT)
    except urllib.error.HTTPError as e:
        e.close()
        log("gateway: HTTP %d" % e.code)
        return 2
    except (urllib.error.URLError, OSError) as e:
        log("gateway: %s" % e)
        return 2
    buf = ""
    try:
        while True:
            chunk = resp.readline()
            if not chunk:
                break  # EOF: the stream closed
            buf += chunk.decode("utf-8", "replace")
            # SSE frames end at a blank line; keep the partial tail buffered.
            while "\n\n" in buf:
                frame, buf = buf.split("\n\n", 1)
                handle_sse_frame(frame, opts)
    except (KeyboardInterrupt, OSError):
        pass  # interrupt or dropped connection: treat as stream end
    finally:
        resp.close()
    if buf.strip():
        handle_sse_frame(buf, opts)
    return 0


def cmd_wait(argv):
    """`llm-use wait` entry point: parse options, load config, and run the
    one-shot or stream wait. Returns the process exit code."""
    try:
        opts = parse_wait_args(argv)
    except RuntimeFailure as e:
        log(str(e))
        return e.code
    if opts is None:
        print(WAIT_USAGE)
        return 0
    try:
        cfg = paths.load_config()
    except paths.ConfigError as e:
        log(str(e))
        return 2
    try:
        return wait_stream(cfg, opts) if opts["stream"] else wait_once(cfg, opts)
    except KeyboardInterrupt:
        return 130