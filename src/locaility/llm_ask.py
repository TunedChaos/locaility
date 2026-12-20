"""llm-ask: send a prompt to the LOCAL model server and print only the answer.

  llm-ask MODEL|auto[:TASK] [-s system|@file] [-f file]... [-t max_tokens] [--temp X] [--json]
          [--task TASK] [--tier small|medium|large] [--allow-swap] [--agent NAME]
          [--show-thinking] [--tag label] [--down] [--notify-url URL] [--on-done CMD]
          [--then MODEL "instruction"]... "prompt"
  llm-ask chain SPEC.json [options] ["task input"]
  llm-ask skip --agent NAME --reason REASON [--tag label]
  llm-ask cloud --agent NAME --task-id T --tokens-in N --tokens-out M [--cached N] [--model M] [--tag label] [--reason R]
  llm-ask usage [--since 7d] [--days N]

--agent NAME tags requests as the calling agent (X-LOCAILITY-Agent header and
the direct usage record); it falls back to LOCAILITY_AGENT, then llm-ask.
Empty names fall back to the default.

--notify-url URL asks the gateway (issue #34) to POST the task outcome event
(task.completed / task.failed) to this URL when each round of this invocation
finishes (one per chain step).
--on-done CMD runs a shell command after the last step with
LOCAILITY_TASK_STATUS (ok/error), LOCAILITY_MODEL, and LOCAILITY_TASK_ID set.

When the gateway is running, requests go through it (queued, and the gateway logs usage).
Otherwise the model is loaded through llm-use (within the slot budget, locked). The server is only
stopped with --down; when your work is finished run: llm-use down
Every successful call records counts (never prompt or response text) in the usage database (locaility.db).
"skip" logs that a non-trivial unit of work skipped the local pass; it always exits 0.
"cloud" records cloud-side token usage for one task (issue #18), so the dashboard can show recorded
cloud tokens alongside local ones.
"usage" prints totals and the local vs non-local ratio.
Exit codes: 0 ok, 2 usage error, 3 model load failed, 4 server or HTTP error, 5 empty answer.
"""
import argparse
import datetime
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request

from . import gwclient, llm_use, paths, selector, usage_db
from .runtime import RuntimeFailure, get_runtime, is_downloaded


DEFAULT_MAX_TOKENS = 8192  # reasoning tokens count toward max_tokens
TIMEOUT = 1800
SKIP_REASONS = ("trivial", "live-call", "voice", "current-facts", "model-unavailable", "other")


class AskError(Exception):
    def __init__(self, msg, code=4):
        super().__init__(msg)
        self.code = code


def warn(msg):
    print("llm-ask: " + msg, file=sys.stderr)


def resolve_agent(explicit, default):
    """Resolve the agent name used for X-LOCAILITY-Agent tagging (issue #19):
    the explicit value (--agent flag or an MCP argument) wins, then the
    LOCAILITY_AGENT environment variable, then the default. Empty values
    (after stripping) are rejected and fall through to the next source.
    Mirrors resolve_agent in gateway/src/cli_ask.rs."""
    for value in (explicit, os.environ.get("LOCAILITY_AGENT")):
        if value and value.strip():
            return value.strip()
    return default


def append_usage(rec):
    """Record one usage row in the usage database. Never raises."""
    try:
        conn = usage_db.connect()
        try:
            ok = usage_db.record_successful_local(rec, conn)
        finally:
            conn.close()
    except Exception:
        ok = usage_db.record(rec)
    if not ok:
        warn("could not write the usage log")
    return ok


def split_think(text):
    """Return (answer, reasoning) with every think block removed from the answer."""
    text = text or ""
    parts = [m.strip() for m in re.findall(r"<think>(.*?)</think>", text, re.S)]
    text = re.sub(r"<think>.*?</think>", "", text, flags=re.S)
    if "<think>" in text:
        text, rest = text.split("<think>", 1)
        parts.append(rest.strip())
    elif "</think>" in text:
        before, text = text.rsplit("</think>", 1)
        parts.append(before.strip())
    return text.strip(), "\n\n".join(p for p in parts if p)


class Session:
    """Loads models through llm-use logic and talks to the OpenAI-compatible endpoint."""

    def __init__(self, agent="llm-ask"):
        self.cfg = paths.load_config()
        self.rt = get_runtime(self.cfg)
        self.gateway = gwclient.is_up(self.cfg)
        self.url = gwclient.url(self.cfg) if self.gateway else None
        self.headers = {}
        # Issue #19: the calling-agent name sent as X-LOCAILITY-Agent and
        # stored in the direct usage record; resolved by the caller.
        self.agent = agent
        # One task id for the whole invocation (issue #16): a chain shares it
        # across its steps so the gateway holds one slot claim for the task.
        self.task_id = "ask-%d-%d" % (os.getpid(), time.time_ns())
        # Issue #34: one-shot callback URL the gateway posts task-outcome
        # events to (X-LOCAILITY-Callback-Url), and the last model this
        # session ran (exported to the --on-done hook).
        self.notify_url = None
        self.last_model = ""

    def load(self, model):
        if self.gateway:
            return  # the gateway queues the request and loads the model itself
        try:
            with llm_use.switch_lock():
                self.rt.load(model)
        except RuntimeFailure as e:
            raise AskError("could not load model '%s': %s" % (model, e), 3)
        self.url = self.rt.url_for(model) or self.rt.base_url()

    def post(self, body):
        hdrs = {"Content-Type": "application/json", "Authorization": "Bearer local"}
        hdrs.update(self.headers)
        req = urllib.request.Request(self.url + "/v1/chat/completions", data=json.dumps(body).encode(),
                                     headers=hdrs, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
                return json.loads(r.read().decode("utf-8", "replace"))
        except urllib.error.HTTPError as e:
            raise AskError("HTTP %d: %s" % (e.code, e.read(300).decode("utf-8", "replace")), 4)
        except (urllib.error.URLError, OSError) as e:
            raise AskError("server not reachable: %s" % e, 4)
        except ValueError:
            raise AskError("server returned a response that is not JSON", 4)

    def ask(self, model, system, user, max_tokens, temp, json_mode, tag, step=1, steps_total=1):
        self.load(model)
        messages = ([{"role": "system", "content": system}] if system else []) + [{"role": "user", "content": user}]
        body = {"model": model if self.gateway else self.rt.api_model(model), "messages": messages, "max_tokens": max_tokens, "stream": False}
        if temp is not None:
            body["temperature"] = temp
        if json_mode:
            body["response_format"] = {"type": "json_object"}
        # The X-LOCAILITY-Task* headers bind this request to the task hold the
        # gateway claims for self.task_id (issue #16): one task id per
        # invocation, shared by every chain step, with 1-based step progress.
        # X-LOCAILITY-Agent tags the calling agent (issue #19).
        self.headers = {"X-LOCAILITY-Agent": self.agent,
                        "X-LOCAILITY-Task": self.task_id,
                        "X-LOCAILITY-Task-Pid": str(os.getpid()),
                        "X-LOCAILITY-Task-Steps": str(steps_total),
                        "X-LOCAILITY-Task-Step": str(step)}
        if tag:
            self.headers["X-LOCAILITY-Tag"] = tag
        # Issue #34: the gateway posts the task-outcome event to this one-shot
        # URL when the round finishes (gateway path only, mirroring cli_ask.rs).
        if self.notify_url and self.gateway:
            self.headers["X-LOCAILITY-Callback-Url"] = self.notify_url
        t0 = time.time()
        res = self.post(body)
        seconds = time.time() - t0
        if not isinstance(res, dict) or res.get("error"):
            raise AskError("server error: %s" % str(res.get("error") if isinstance(res, dict) else res)[:300], 4)
        usage = res.get("usage") or {}
        rec = {"kind": "local", "agent": self.agent, "model": model, "outcome": "ok", "endpoint": "/v1/chat/completions",
               "prompt_tokens": int(usage.get("prompt_tokens") or 0),
               "completion_tokens": int(usage.get("completion_tokens") or 0), "latency_ms": int(seconds * 1000)}
        if tag:
            rec["tag"] = tag
        if not self.gateway:  # the gateway writes its own record
            append_usage(rec)
        choice = (res.get("choices") or [{}])[0]
        msg = choice.get("message") or {}
        answer, inline = split_think(msg.get("content"))
        reasoning = (msg.get("reasoning_content") or msg.get("reasoning") or "").strip() or inline
        if not answer:
            raise AskError("output hit the token limit before an answer; raise -t" if choice.get("finish_reason") == "length"
                           else "empty answer", 5)
        if choice.get("finish_reason") == "length":
            warn("output was cut at the token limit; raise -t for a complete answer")
        return answer, reasoning


def read_text(path, what):
    try:
        with open(os.path.expanduser(path), encoding="utf-8") as f:
            return f.read()
    except (OSError, UnicodeDecodeError) as e:
        raise AskError("cannot read %s %s: %s" % (what, path, e), 2)


def system_text(value):
    if not value:
        return None
    return read_text(value[1:], "system prompt file") if value.startswith("@") else value


def build_steps_prompt(first, steps, outputs, i):
    if i == 0:
        return first
    prev = "".join("## Step %d (%s)\n%s\n\n" % (j + 1, steps[j]["model"], o) for j, o in enumerate(outputs))
    return "Original request:\n%s\n\nPrevious step outputs:\n%s\nYour instruction for this step:\n%s" % (first, prev, steps[i]["prompt"])


def resolve_step_model(session, target, task=None, tier=None, allow_swap=False):
    parsed = selector.parse_auto_target(target)
    if parsed is None:
        return target
    inline_task, inline_tier = parsed
    snaps = llm_use.collect_slot_snapshots(session.cfg, session.rt, session.gateway)
    try:
        pick = selector.select_model(
            session.cfg, snaps, is_downloaded,
            task=task or inline_task, tier=tier or inline_tier,
            allow_swap=allow_swap, require_downloaded=True,
        )
    except ValueError as e:
        raise AskError(str(e), 3)
    warn("auto -> %s (%s, %s)" % (pick["model"], pick["tier"], pick["reason"]))
    return pick["model"]


def run_steps(session, steps, args, task_input):
    files = "".join("--- file: %s ---\n%s\n--- end file ---\n\n" % (p, read_text(p, "file")) for p in args.file)
    first = files + ((task_input.strip() + "\n\n") if task_input else "") + steps[0]["prompt"]
    outputs, reasoning = [], ""
    resolved_models = []
    for i, st in enumerate(steps):
        if len(steps) > 1:
            warn("step %d/%d model %s" % (i + 1, len(steps), st["model"]))
        model_name = resolve_step_model(
            session, st["model"],
            task=getattr(args, "task", None),
            tier=getattr(args, "tier", None),
            allow_swap=getattr(args, "allow_swap", False),
        )
        resolved_models.append(model_name)
        session.last_model = model_name  # exported to the --on-done hook (issue #34)
        prompt_text = first if i == 0 else (
            "Original request:\n%s\n\nPrevious step outputs:\n%s\nYour instruction for this step:\n%s"
            % (first, "".join("## Step %d (%s)\n%s\n\n" % (j + 1, resolved_models[j], o) for j, o in enumerate(outputs)), st["prompt"])
        )
        answer, reasoning = session.ask(
            model_name, system_text(st.get("system")) or system_text(args.system),
            prompt_text,
            int(st.get("max_tokens") or args.max_tokens or DEFAULT_MAX_TOKENS),
            st["temp"] if st.get("temp") is not None else args.temp,
            args.json and i == len(steps) - 1, args.tag, i + 1, len(steps))
        outputs.append(answer)
    out = outputs[-1]
    if args.json:
        m = re.match(r"^```(?:json)?\s*(.*?)\s*```$", out, re.S)
        out = m.group(1) if m else out
        try:
            json.loads(out)
        except ValueError:
            warn("the answer is not valid JSON")
    if args.show_thinking and reasoning:
        return "<think>\n%s\n</think>\n\n%s" % (reasoning, out)
    return out


def load_spec(path):
    try:
        spec = json.loads(read_text(path, "chain spec"))
    except ValueError as e:
        raise AskError("chain spec is not valid JSON: %s" % e, 2)
    steps = spec.get("steps") if isinstance(spec, dict) else None
    if not isinstance(steps, list) or not steps:
        raise AskError('chain spec needs a non-empty "steps" list', 2)
    for k, st in enumerate(steps, 1):
        if not (isinstance(st, dict) and isinstance(st.get("model"), str) and isinstance(st.get("prompt"), str)
                and st["model"] and st["prompt"].strip()):
            raise AskError('chain step %d needs string fields "model" and "prompt"' % k, 2)
    return steps


def read_prompt(value, required):
    if value is not None and value != "-":
        return value
    if value is None and not required:
        return None
    if sys.stdin.isatty():
        raise AskError("no prompt given (pass it as an argument or on stdin)", 2)
    text = sys.stdin.read()
    if not text.strip():
        raise AskError("no prompt given (stdin was empty)", 2)
    return text


def cmd_skip(argv):
    """Log a skipped local pass. Always returns 0 so it can never break the calling agent."""
    vals = {"--agent": "unknown", "--reason": "other", "--tag": None}
    try:
        i = 0
        while i < len(argv):
            name, sep, inline = argv[i].partition("=")
            if name in vals:
                if sep:
                    val = inline
                else:
                    val = argv[i + 1] if i + 1 < len(argv) else ""
                    i += 1
                if val:
                    vals[name] = val
            i += 1
    except Exception:
        pass
    rec = {"agent": vals["--agent"] or "unknown",
           "reason": vals["--reason"] if vals["--reason"] in SKIP_REASONS else "other", "kind": "skip"}
    if vals["--tag"]:
        rec["tag"] = vals["--tag"]
    try:
        append_usage(rec)
    except Exception:
        pass
    return 0


def parse_count(v):
    """Parse a non-negative integer argument value; None when absent or bad.
    Mirrors parse_count in gateway/src/cli_usage.rs."""
    try:
        n = int(v)
    except (TypeError, ValueError):
        return None
    return n if n >= 0 else None


def cmd_cloud(argv):
    """Record cloud-side token usage for one task (issue #18). Mirrors the
    gateway's POST /admin/usage/cloud and cli_usage.rs cmd_cloud: writes
    straight to the usage database, like `llm-ask skip`. Always safe to call;
    returns 0 on success, 2 when required flags are missing, 1 on a write error."""
    vals = {"--agent": "unknown", "--task-id": None, "--tokens-in": None, "--tokens-out": None,
            "--cached": 0, "--model": None, "--tag": None, "--reason": None}
    try:
        i = 0
        while i < len(argv):
            name, sep, inline = argv[i].partition("=")
            if name in vals:
                if sep:
                    val = inline
                else:
                    val = argv[i + 1] if i + 1 < len(argv) else ""
                    i += 1
                if name in ("--tokens-in", "--tokens-out"):
                    vals[name] = parse_count(val)
                elif name == "--cached":
                    n = parse_count(val)
                    if n is not None:
                        vals[name] = n
                elif val:
                    vals[name] = val
            i += 1
    except Exception:
        pass
    if not vals["--task-id"] or vals["--tokens-in"] is None or vals["--tokens-out"] is None:
        warn("llm-ask cloud: --task-id, --tokens-in and --tokens-out are required")
        return 2
    rec = {"agent": vals["--agent"] or "unknown", "task_id": vals["--task-id"],
           "tokens_in": vals["--tokens-in"], "tokens_out": vals["--tokens-out"],
           "cached_tokens": vals["--cached"]}
    for key in ("model", "tag", "reason"):
        if vals["--" + key]:
            rec[key] = vals["--" + key]
    try:
        ok = usage_db.record_cloud(rec)
    except Exception:
        ok = False
    if not ok:
        warn("could not record cloud usage")
        return 1
    return 0


def parse_since(value):
    m = re.fullmatch(r"(\d+)([mhdw])", value or "")
    if not m:
        raise AskError("bad --since value '%s' (use e.g. 30m, 12h, 7d, 2w)" % value, 2)
    unit = {"m": "minutes", "h": "hours", "d": "days", "w": "weeks"}[m.group(2)]
    return datetime.datetime.now().astimezone() - datetime.timedelta(**{unit: int(m.group(1))})


def read_usage(cutoff=None):
    try:
        return usage_db.rows(since=cutoff)
    except Exception as e:
        warn("could not read the usage log: %s" % e)
        return []


def summarize(rows):
    """Return (by_model, by_tag, ratio) where ratio has local, nonlocal, share, agents, reasons."""
    by_model, by_tag, agents, reasons = {}, {}, {}, {}
    local = nonlocal_ = 0
    for r in rows:
        if r.get("kind") == "local" and r.get("outcome") not in (None, "ok"):
            continue  # queue timeouts and backend errors are history, not completed local work
        is_local = (r.get("kind") == "local") if "kind" in r else (r.get("local") is not False)
        a = str(r.get("agent") or "unknown")
        g = agents.setdefault(a, [0, 0])
        if is_local:
            local += 1
            g[0] += 1
            for groups, key in ((by_model, r.get("model", "?")), (by_tag, r.get("tag") or "(none)")):
                t = groups.setdefault(key, [0, 0, 0, 0.0])
                t[0] += 1
                t[1] += int(r.get("prompt_tokens") or 0)
                t[2] += int(r.get("completion_tokens") or 0)
                t[3] += float(r.get("seconds") or (r.get("latency_ms") or 0) / 1000.0)
        else:
            nonlocal_ += 1
            g[1] += 1
            reason = str(r.get("reason") or "other")
            reasons[reason] = reasons.get(reason, 0) + 1
    total = local + nonlocal_
    ratio = {"local": local, "nonlocal": nonlocal_, "share": (100.0 * local / total) if total else 0.0,
             "agents": agents, "reasons": reasons}
    return by_model, by_tag, ratio


def print_table(head, rows):
    widths = [max(len(str(r[i])) for r in [head] + rows) for i in range(len(head))]
    for r in [head] + rows:
        print("  ".join(str(c).ljust(widths[i]) if i == 0 else str(c).rjust(widths[i]) for i, c in enumerate(r)))
    print()


def cmd_usage(args):
    cutoff = parse_since(args.since) if args.since else None
    days = args.days if args.days is not None else 7
    dcut = datetime.datetime.now().astimezone() - datetime.timedelta(days=days)
    if args.days is not None and (cutoff is None or dcut > cutoff):
        cutoff = dcut
    by_model, by_tag, _ = summarize(read_usage(cutoff))
    if not by_model:
        print("no local usage in that period\n")
    for title, groups in (("model", by_model), ("tag", by_tag)):
        if groups:
            print_table([title, "calls", "prompt", "completion", "seconds"],
                        [[k, v[0], v[1], v[2], "%.1f" % v[3]] for k, v in sorted(groups.items())])
    _, _, ratio = summarize(read_usage(dcut))
    print("Local vs non-local (last %d days):" % days)
    print("local calls %d, non-local (skipped) %d, local share %.1f%%\n" % (ratio["local"], ratio["nonlocal"], ratio["share"]))
    if ratio["agents"]:
        print_table(["agent", "local", "non-local"], [[a, v[0], v[1]] for a, v in sorted(ratio["agents"].items())])
    if ratio["reasons"]:
        print_table(["skip reason", "count"], [[k, v] for k, v in sorted(ratio["reasons"].items(), key=lambda kv: -kv[1])])
    print("(local counts are model calls made through llm-ask or the gateway; non-local counts are logged skips)")


def build_parser():
    ap = argparse.ArgumentParser(prog="llm-ask", description="Ask a LOCAL model and print only the answer.",
                                 epilog="The server is not stopped unless you pass --down; when finished run: llm-use down")
    ap.add_argument("target", help="model name (see: llm-use list), or the spec file with 'chain'")
    ap.add_argument("prompt", nargs="?", help="prompt text; '-' or missing means read stdin")
    ap.add_argument("-s", "--system", help="system prompt text, or @file")
    ap.add_argument("-f", "--file", action="append", default=[], help="file added to the first message (repeatable)")
    ap.add_argument("-t", "--max-tokens", type=int, help="max tokens incl. reasoning (default %d)" % DEFAULT_MAX_TOKENS)
    ap.add_argument("--temp", type=float, help="temperature")
    ap.add_argument("--json", action="store_true", help="ask for JSON output (last step only)")
    ap.add_argument("--show-thinking", action="store_true", help="keep the model's reasoning in the output")
    ap.add_argument("--tag", help="label stored in the usage log")
    ap.add_argument("--task", help="task hint when target is auto")
    ap.add_argument("--tier", choices=("small", "medium", "large"), help="target tier when target is auto")
    ap.add_argument("--agent", help="calling-agent name for usage tagging (X-LOCAILITY-Agent); "
                                    "falls back to LOCAILITY_AGENT, then llm-ask; empty uses the default")
    ap.add_argument("--allow-swap", action="store_true", help="allow auto selection to swap an occupied slot")
    ap.add_argument("--down", action="store_true", help="stop the model server after the call or chain")
    ap.add_argument("--notify-url", help="gateway posts the task outcome event (task.completed/task.failed) "
                                         "to this URL when each round finishes (issue #34)")
    ap.add_argument("--on-done", help="shell command run after the last step with LOCAILITY_TASK_STATUS "
                                      "(ok/error), LOCAILITY_MODEL, and LOCAILITY_TASK_ID set (issue #34)")
    ap.add_argument("--then", nargs=2, action="append", default=[], metavar=("MODEL", "INSTRUCTION"))
    return ap


def run_on_done(hook, code, session):
    """Run the --on-done shell command after the invocation finishes (issue
    #34): sh -c with LOCAILITY_TASK_STATUS (ok/error), LOCAILITY_MODEL, and
    LOCAILITY_TASK_ID in the environment. A hook failure is logged, never fatal."""
    env = dict(os.environ)
    env["LOCAILITY_TASK_STATUS"] = "ok" if code == 0 else "error"
    env["LOCAILITY_MODEL"] = session.last_model
    env["LOCAILITY_TASK_ID"] = session.task_id
    try:
        proc = subprocess.run(["sh", "-c", hook], env=env, stdout=subprocess.DEVNULL)
        if proc.returncode != 0:
            warn("--on-done hook exited %d" % proc.returncode)
    except Exception as e:
        warn("--on-done hook failed to start: %s" % e)


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "skip":
        return cmd_skip(argv[1:])
    if argv and argv[0] == "cloud":
        return cmd_cloud(argv[1:])
    session = None
    args = None
    code = 0
    try:
        if argv and argv[0] == "usage":
            up = argparse.ArgumentParser(prog="llm-ask usage")
            up.add_argument("--since", help="e.g. 30m, 12h, 7d, 2w (default: all time)")
            up.add_argument("--days", type=int, help="ratio window in days (default 7); also limits the tables")
            cmd_usage(up.parse_args(argv[1:]))
            return 0
        chain = bool(argv) and argv[0] == "chain"
        args = build_parser().parse_intermixed_args(argv[1:] if chain else argv)
        if chain and args.then:
            raise AskError("--then cannot be combined with a chain spec", 2)
        # Issue #19: tag requests with the calling agent (flag, env, or default).
        session = Session(resolve_agent(args.agent, "llm-ask"))
        # Issue #34: gateway posts task-outcome events to this one-shot URL.
        session.notify_url = args.notify_url
        if chain:
            steps, task_input = load_spec(args.target), read_prompt(args.prompt, required=False)
        else:
            steps = [{"model": args.target, "prompt": read_prompt(args.prompt, required=True)}]
            steps += [{"model": m, "prompt": ins} for m, ins in args.then]
            task_input = None
        print(run_steps(session, steps, args, task_input))
    except AskError as e:
        warn(str(e))
        code = e.code
    except paths.ConfigError as e:
        warn(str(e))
        code = 2
    except KeyboardInterrupt:
        code = 130
    except BrokenPipeError:
        code = 0
    finally:
        if session is not None and args is not None and args.down:
            try:
                llm_use.main(["down"])
            except Exception as e:
                warn("could not stop the server: %s" % e)
    # Issue #34: local completion hook, best-effort, never affects the exit code.
    if session is not None and args is not None and args.on_done:
        run_on_done(args.on_done, code, session)
    return code


if __name__ == "__main__":
    sys.exit(main())
