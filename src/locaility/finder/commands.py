# src/locaility/finder/commands.py
"""The llm-find subcommands: status, installed, caps, need, get, remove, pending, run-pending."""

import json
import os
import shutil
import sys
from datetime import datetime

from locaility import finder_estimate, paths, planner, runtime

from .actions import (derive_name, downloads_db, gguf_files, hf_cmd, log_download, name_taken,
                      notify_gateway, pending_rows, queue_pending, quant_size, register_gguf,
                      register_tool, repo_slug, tool_cmds, tool_files, verify_files, _run)
from .hf import (fetch_details, fit_flag, find_candidates, model_caps, pick_quant, pick_quant_by_estimate,
                 providers, quant_groups, resolve, tool_installed, tool_size)
from .state import (GIB, FindError, acquire_lock, fmt_gib, load_catalog, load_raw_config,
                    machine, models_of, save_config, tools_of)

def cmd_status(args):
    st = machine(load_raw_config())
    if args.json:
        print(json.dumps(st, indent=2))
        return 0
    print("HF hub:        %s" % st["hub"])
    print("profile:       %s" % st["profile"])
    print("memory budget: %s GiB" % fmt_gib(st["memory_budget_gib"]))
    print("free disk:     %s GiB (margin %s GiB -> usable %s GiB)"
          % (fmt_gib(st["disk_free_gib"]), fmt_gib(st["disk_margin_gib"]),
             fmt_gib(st["usable_disk_gib"])))
    print("free RAM:      %s GiB" % fmt_gib(st["ram_free_gib"]))
    print("slots:         %s" % ", ".join(
        "%s(%s GiB)" % (s.get("name"), fmt_gib(s.get("memory_gib"))) for s in st["slots"]))
    print("download:      %s" % ("RUNNING" if st["download_running"] else "idle"))
    print("time:          %s  (quiet hours %s: %s)"
          % (st["local_time"], st["quiet_hours"],
             "inside" if st["inside_quiet"] else "outside"))
    return 0


def cmd_installed(args):
    cfg = load_raw_config()
    rows = []
    for m in models_of(cfg):
        rows.append({
            "type": "model", "name": m.get("name"), "installed": runtime.is_downloaded(m),
            "source": m.get("source"), "context": m.get("context"),
            "memory_gib": m.get("memory_gib"),
            "capabilities": sorted(model_caps(m)),
            "added_by": m.get("added_by"),
        })
    for name, t in tools_of(cfg).items():
        rows.append({
            "type": "tool", "name": name, "installed": tool_installed(t),
            "model_repo": t.get("model_repo"), "venv": t.get("venv"),
            "size_gib": t.get("size_gib"),
            "capabilities": t.get("capabilities") or [],
            "run": t.get("run", ""),
            "added_by": t.get("added_by"),
        })
    if args.json:
        print(json.dumps(rows, indent=2))
        return 0
    for r in rows:
        flag = "yes" if r["installed"] else "no"
        if r["type"] == "model":
            print("%-20s [model] installed=%-3s ctx=%s mem=%sGiB caps=%s"
                  % (r["name"], flag, r["context"], fmt_gib(r["memory_gib"]),
                     ", ".join(r["capabilities"])))
        else:
            print("%-20s [tool]  installed=%-3s size=%sGiB caps=%s"
                  % (r["name"], flag, fmt_gib(r["size_gib"]), ", ".join(r["capabilities"])))
            print("    run: %s" % r["run"])
    return 0


def cmd_caps(args):
    cfg = load_raw_config()
    caps, _recipes = load_catalog()
    out = []
    for name, spec in caps.items():
        who = providers(name, cfg)
        out.append({
            "name": name, "kind": spec.get("kind"), "pipeline": spec.get("pipeline"),
            "desc": spec.get("desc"), "keywords": spec.get("keywords", [])[:4],
            "covered_by": who,
        })
    if args.json:
        print(json.dumps(out, indent=2))
        return 0
    for r in out:
        cover = ("COVERED by " + ", ".join(r["covered_by"])) if r["covered_by"] else "NOT COVERED"
        print("%-20s [%s] %-28s %s" % (r["name"], r["kind"], r["pipeline"], cover))
    return 0


def _print_row(row, st):
    flag = fit_flag(row, st)
    quant = ("  quant=%s" % row["quant"]) if row.get("quant") else ""
    size = fmt_gib(row["size_gib"]) if row.get("size_known", True) else "?"
    fit = (row.get("fit") or {}).get("fits", "unknown")
    print("  %-52s %6s GiB%s  dl=%s likes=%s  %s  [%s, fit=%s]"
          % (row["id"], size, quant, row["downloads"], row["likes"],
             row["last_modified"], flag, fit))


def cmd_need(args):
    cfg = load_raw_config()
    caps, _recipes = load_catalog()
    st = machine(cfg, max_gb=args.max_gb)
    budget_gib = args.max_gb if args.max_gb is not None else st["memory_budget_gib"]
    try:
        resolved = resolve(args.words, caps)
    except FindError as e:
        print("llm-find: %s" % e, file=sys.stderr)
        return e.code

    covered, candidates = {}, {}
    for cap in resolved:
        spec = dict(caps.get(cap, {}), name=cap)
        who = providers(cap, cfg)
        covered[cap] = who
        if who and not args.all:
            continue
        try:
            candidates[cap] = find_candidates(spec, spec.get("kind", "gguf"),
                                              budget_gib * GIB, args.gated, st)
        except FindError as e:
            print("llm-find: %s" % e, file=sys.stderr)
            return e.code

    if args.json:
        print(json.dumps({
            "query": " ".join(args.words), "resolved": resolved, "covered": covered,
            "candidates": candidates,
            "budget": {"memory_budget_gib": st["memory_budget_gib"],
                       "free_disk_gib": st["disk_free_gib"],
                       "disk_margin_gib": st["disk_margin_gib"],
                       "quiet_hours": st["quiet_hours"],
                       "inside_quiet": st["inside_quiet"]},
        }, indent=2))
        return 0

    for cap in resolved:
        who = covered[cap]
        if who:
            print("%s: COVERED by %s" % (cap, ", ".join(who)))
        else:
            print("%s: NOT COVERED" % cap)
    for cap in resolved:
        rows = candidates.get(cap)
        if rows is None:
            continue
        print("\n%s candidates:" % cap)
        fitting = [r for r in rows if fit_flag(r, st) == "FITS"]
        for r in fitting[:args.limit]:
            _print_row(r, st)
            if getattr(args, "explain", False):
                p = r.get("score_parts", {})
                print("      score %.3f = 0.40 fit %.2f + 0.30 capability %.2f + 0.20 recency %.2f + 0.10 popularity %.2f;"
                      " est %s GiB (%s), params %sB%s"
                      % (r.get("score", 0), p.get("fit", 0), p.get("capability", 0), p.get("recency", 0),
                         p.get("popularity", 0), r.get("est_gib"), r.get("est_method"), r.get("params_b"),
                         (", active %sB (MoE)" % r["active_params_b"]) if r.get("moe") else ""))
        rest = len(rows) - len(fitting)
        print("  reminder: dry run first with \"llm-find get <repo> --capability %s\"" % cap)
    return 0



# --------------------------------------------------------------------------- get subcommand

def cmd_get(args):
    cfg = load_raw_config()
    caps, _recipes = load_catalog()
    cap = args.capability
    if cap not in caps:
        raise FindError("unknown capability '%s'. Known: %s" % (cap, ", ".join(sorted(caps))), 2)
    spec = caps[cap]
    kind = spec.get("kind", "gguf")
    date = datetime.now().astimezone().strftime("%Y-%m-%d")
    name = args.name or derive_name(args.repo)

    # guard 1: repo must exist and not be gated (fetch_details raises exit 3 otherwise)
    detail = fetch_details(args.repo)
    if detail.get("gated"):
        raise FindError("repo %s is gated; llm-find does not download gated models" % args.repo, 3)
    siblings = detail.get("siblings", [])

    # guard 2: the name must not collide with a configured model or tool
    if name_taken(name, cfg):
        raise FindError("name '%s' is already taken (config models or tools)" % name, 8)

    st = machine(cfg, max_gb=args.max_gb)
    if getattr(args, "slot", None):
        st["slots"] = [x for x in st["slots"] if x["name"] == args.slot]
        if not st["slots"]:
            raise FindError("unknown slot '%s'" % args.slot, 2)
    margin_gib = st["disk_margin_gib"]
    free_gib = st["disk_free_gib"]
    budget_gib = args.max_gb if args.max_gb is not None else st["memory_budget_gib"]
    large_gib = st["large_download_gib"]
    vision = cap == "vision"

    quant, size_bytes, files = None, 0, []
    params = finder_estimate.parse_params(args.repo, detail)
    ctx = int(args.ctx) if args.ctx else planner.DEFAULT_CONTEXT
    est, fitres = None, None
    if kind == "gguf":
        groups, _has_mm = quant_groups(siblings)
        if args.quant:
            quant = args.quant
            size_bytes = quant_size(siblings, quant)
            if size_bytes <= 0:
                raise FindError("quant '%s' not found in %s" % (quant, args.repo), 2)
            picked = pick_quant_by_estimate({quant: size_bytes}, params, st, ctx)
        else:
            picked = pick_quant_by_estimate(groups, params, st, ctx)
            if picked is None:
                quant, size_bytes, _too_big = pick_quant(groups, budget_gib * GIB)
            if quant is None and picked is None:
                raise FindError("no gguf files in %s" % args.repo, 2)
        if picked:
            quant, size_bytes, _too_big, est, fitres = picked
        files = gguf_files(siblings, quant, vision)
    else:
        files = tool_files(siblings, args.include or [])
        size_bytes = tool_size(siblings)
        if not files:
            raise FindError("no weight files found in %s" % args.repo, 2)
    size_gib = size_bytes / GIB

    blocked = []
    # guard 3: memory budget (the user can raise it with --max-gb)
    if est is not None:
        if fitres["fits"] not in ("slot", "offload"):
            blocked.append((6, "estimated %s GiB (weights, KV cache at %d context, overhead; %s) fits no slot "
                            "(raise with --max-gb, pick a smaller --quant, or lower --ctx)"
                            % (fmt_gib(est["total_gib"]), ctx, est["method"])))
    elif size_gib > budget_gib:
        blocked.append((6, "size %s GiB exceeds the memory budget %s GiB (raise with --max-gb)"
                        % (fmt_gib(size_bytes / GIB), fmt_gib(budget_gib))))
    # guard 4: disk (size + margin must fit the free disk)
    if size_gib + margin_gib > free_gib:
        blocked.append((5, "not enough free disk: need %s GiB (size + margin), %s GiB free"
                        % (fmt_gib((size_bytes + margin_gib * GIB) / GIB), fmt_gib(free_gib))))
    # guard 5: quiet hours for large downloads
    quiet_ok = size_gib < large_gib or st["inside_quiet"] or args.now
    if not quiet_ok:
        blocked.append((7, "large download: run inside quiet hours (%s local), pass --now if "
                        "the current task needs it right now, or --schedule to queue it"
                        % st["quiet_hours"]))
    # guard 6: one download at a time
    lock_free = not st["download_running"]
    if not lock_free:
        blocked.append((4, "another download is in progress"))

    # --schedule queues the download for the next quiet-hours window when the only blockers
    # are quiet hours or a running download; real problems (memory, disk) still fail.
    if args.schedule and all(code in (4, 7) for code, _ in blocked):
        plan = {
            "repo": args.repo, "capability": cap, "kind": kind, "name": name,
            "quant": quant, "files": files, "size_bytes": size_bytes, "ctx": ctx,
            "slot": getattr(args, "slot", None),
            "pip": args.pip, "python": args.python, "run": args.run, "agent": args.agent,
        }
        queue_pending(plan)
        print("scheduled: %s (%s GiB) for the quiet hours %s; see \"llm-find pending\""
              % (name, fmt_gib(size_bytes / GIB), st["quiet_hours"]))
        print("cron example: */30 * * * * %s run-pending" % paths.kit_path("bin", "llm-find"))
        return 0

    if est is not None:
        print("estimate:    %s GiB total (%s), %s%s -> %s%s" % (
            fmt_gib(est["total_gib"]), est["method"],
            ("%sB params" % params["total_b"]) if params["total_b"] else "params unknown",
            (", MoE with %sB active (offload needs %s GiB in the slot)" % (params["active_b"], fmt_gib(est["offload_vram_gib"])))
            if params["moe"] else "",
            fitres["fits"], (" in " + fitres["slot"]) if fitres.get("slot") else ""))
    _print_plan(args, spec, kind, name, date, quant, files, size_bytes, st,
                budget_gib, margin_gib, blocked)
    if blocked:
        return blocked[0][0]
    if not args.download:
        print("\ndry run: nothing downloaded. Re-run with --download to fetch and register.")
        return 0
    _do_get(args, spec, kind, cap, name, date, quant, files, size_bytes, detail, st, cfg)
    return 0


def _print_plan(args, spec, kind, name, date, quant, files, size_bytes, st,
                budget_gib, margin_gib, blocked):
    print("repo:        %s" % args.repo)
    print("capability:  %s (%s)" % (args.capability, spec.get("desc", "")))
    print("kind:        %s" % kind)
    print("name:        %s" % name)
    if kind == "gguf":
        print("quant:       %s" % quant)
    print("files:" if kind == "gguf" else "weight files:")
    for f in files:
        print("  %s" % f)
    print("size:        %s GiB" % fmt_gib(size_bytes / GIB))
    print("free disk:   %s GiB, margin %s GiB -> disk %s"
          % (fmt_gib(st["disk_free_gib"]), fmt_gib(margin_gib),
             "OK" if size_bytes / GIB + margin_gib <= st["disk_free_gib"] else "NOT OK"))
    print("memory:      %s GiB budget (override --max-gb) -> %s"
          % (fmt_gib(budget_gib), "fits" if size_bytes / GIB <= budget_gib else "DOES NOT FIT"))
    print("quiet hours: %s (%s local, %s)"
          % ("inside" if st["inside_quiet"] else "outside", st["quiet_hours"],
             "needed" if size_bytes / GIB >= st["large_download_gib"] and not args.now else "n/a"))
    print("lock:        %s" % ("free" if not st["download_running"] else "HELD by another download"))
    print("commands:")
    if kind == "gguf":
        print("  " + hf_cmd(args.repo, files, "HF_XET_NUM_CONCURRENT_RANGE_GETS=4"))
    else:
        for c, _e in tool_cmds(name, args.python, args.pip, args.repo, files):
            print("  " + c)
    print("registers:")
    if kind == "gguf":
        print("  config models.%s" % name)
    else:
        print("  config tools.%s (venv %s)" % (name, paths.state_path("tools", name)))
    for code, msg in blocked:
        print("BLOCKED (%d): %s" % (code, msg))
    if blocked:
        print("dry run: not downloading; fix the BLOCKED items above"
              if not args.download else "aborted: nothing downloaded")


def _do_get(args, spec, kind, cap, name, date, quant, files, size_bytes, detail, st, cfg):
    """Guards passed and the plan printed. Take the lock and hold it for the whole operation:
    download, venv creation, verification, registration."""
    acquire_lock()
    recipe = (load_catalog()[1] or {}).get(cap) or {}
    if kind != "gguf":  # install recipes are data in rules/capabilities.json
        args.pip = args.pip or recipe.get("pip")
        args.run = args.run or recipe.get("run")
        if args.python in (None, "python3") and recipe.get("python") and shutil.which("uv"):
            args.python = recipe["python"]  # uv can fetch this Python version
    siblings = detail.get("siblings", [])
    sizes = {s.get("rfilename"): int(s.get("size") or 0) for s in siblings}
    expected = [(f, sizes.get(f, 0)) for f in files]
    if kind == "gguf":
        if _run(hf_cmd(args.repo, files, "HF_XET_NUM_CONCURRENT_RANGE_GETS=4")) != 0:
            raise FindError("hf download failed; nothing registered", 3)
    else:
        for c, extra in tool_cmds(name, args.python, args.pip, args.repo, files):
            if _run(c, extra) != 0:
                raise FindError("tool command failed (%s); nothing registered" % c, 3)
    ok, bad = verify_files(repo_slug(args.repo), expected)
    if not ok:
        raise FindError("verification failed: %s is missing or has the wrong size in the hub "
                        "cache; nothing registered" % bad, 9)

    params = finder_estimate.parse_params(args.repo, detail)
    est = None
    ctx = int(args.ctx) if args.ctx else planner.DEFAULT_CONTEXT
    if kind == "gguf":
        bpw = finder_estimate.bpw_for(quant)
        if bpw and (params["total_b"] or size_bytes):
            est = finder_estimate.estimate(
                params["total_b"], bpw, ctx,
                active_b=params["active_b"], kv_factor=st["kv_factor"], file_bytes=size_bytes)
        register_gguf(cfg, name, args.repo, quant, size_bytes, cap, date, ctx, est,
                      getattr(args, "slot", None), params_b=params.get("total_b"))
        print("registered:  %s (model id for llm-ask, llm-use, and the gateway)" % name)
    else:
        run = args.run or "see https://huggingface.co/%s" % args.repo
        register_tool(cfg, name, args.repo, size_bytes, cap, run, date)
        print("registered:  %s (tool)" % name)
        print("run:         %s" % run)
    notify_gateway(cfg)
    log_download(name, args.repo, cap, kind, size_bytes, quant, args.agent)
    print("download log: %s" % paths.state_path("downloads.jsonl"))


def cmd_pending(args):
    rows = pending_rows()
    if args.json:
        print(json.dumps(rows, indent=2))
        return 0
    if not rows:
        print("no pending downloads")
        return 0
    for r in rows:
        print("#%s %-20s %-8s %s GiB" % (r["id"], r["model"], r["state"],
                                         fmt_gib((r["bytes_total"] or 0) / GIB)))
    return 0


def cmd_run_pending(args):
    rows = pending_rows()
    if not rows:
        print("no pending downloads")
        return 0
    row = rows[0]
    plan = json.loads(row["source"])
    st = machine(load_raw_config())
    size_gib = (row["bytes_total"] or 0) / GIB
    if not (args.force or st["inside_quiet"] or size_gib < st["large_download_gib"]):
        print("BLOCKED (7): %s is a %s GiB download and it is outside quiet hours (%s local)."
              " Use --force, or wait for the window."
              % (row["model"], fmt_gib(size_gib), st["quiet_hours"]), file=sys.stderr)
        return 7
    if not args.force and st["download_running"]:
        print("BLOCKED (4): another download is in progress", file=sys.stderr)
        return 4
    con = downloads_db()
    con.execute("UPDATE downloads SET state='running', started_at=? WHERE id=?",
                (datetime.now().astimezone().isoformat(timespec="seconds"), row["id"]))
    con.commit()
    con.close()

    repo = plan["repo"]
    files = plan.get("files") or []
    if not files:
        # Rebuild the file list from the repo (the queue may predate a repo update).
        try:
            detail = fetch_details(repo)
        except FindError as e:
            con = downloads_db()
            con.execute("UPDATE downloads SET state='failed', error=? WHERE id=?",
                        (str(e), row["id"]))
            con.commit()
            con.close()
            raise
        siblings = detail.get("siblings", [])
        if plan.get("kind") == "gguf":
            files = gguf_files(siblings, plan.get("quant") or "Q4_K_M", False)
        else:
            files = tool_files(siblings, [])
    try:
        acquire_lock()
    except FindError:
        con = downloads_db()
        con.execute("UPDATE downloads SET state='pending' WHERE id=?", (row["id"],))
        con.commit()
        con.close()
        raise
    try:
        if plan.get("kind") == "gguf":
            rc = _run(hf_cmd(repo, files, "HF_XET_NUM_CONCURRENT_RANGE_GETS=4"))
        else:
            rc = 0
            for c, extra in tool_cmds(plan["name"], plan.get("python"), plan.get("pip"),
                                      repo, files):
                rc = _run(c, extra)
                if rc != 0:
                    break
        if rc != 0:
            raise FindError("download command failed", 3)
    except FindError:
        con = downloads_db()
        con.execute("UPDATE downloads SET state='failed', finished_at=? WHERE id=?",
                    (datetime.now().astimezone().isoformat(timespec="seconds"), row["id"]))
        con.commit()
        con.close()
        raise
    con = downloads_db()
    con.execute("UPDATE downloads SET state='done', finished_at=?, bytes_done=bytes_total WHERE id=?",
                (datetime.now().astimezone().isoformat(timespec="seconds"), row["id"]))
    con.commit()
    con.close()
    print("pending #%s (%s) completed." % (row["id"], row["model"]))
    print("note: this only downloads; run \"llm-find get %s --capability %s --download\" to "
          "register it." % (repo, plan.get("capability", "")))
    return 0


# --------------------------------------------------------------------------- remove

def cmd_remove(args):
    cfg = load_raw_config()
    name = args.name
    models = cfg.get("models") if isinstance(cfg.get("models"), dict) else None
    if models is None:
        models = {m["name"]: {k: v for k, v in m.items() if k != "name"}
                  for m in (cfg.get("models") or []) if isinstance(m, dict) and m.get("name")}
        cfg["models"] = models
    tools = tools_of(cfg)
    entry = models.get(name)
    kind = "model"
    if entry is None:
        entry = tools.get(name)
        kind = "tool"
    if entry is None:
        raise FindError("'%s' is not in the config" % name, 2)
    if entry.get("added_by") != "llm-find":
        raise FindError("'%s' was not added by llm-find; remove it by hand" % name, 8)

    if kind == "model":
        repo = (entry.get("source") or "").rsplit(":", 1)[0]
    else:
        repo = entry.get("model_repo") or ""
    others = [m for m in models_of(cfg) if m.get("name") != name
              and repo and repo in (m.get("source") or "")]
    other_tools = [t for n, t in tools.items() if n != name and t.get("model_repo") == repo]
    keep_cache = bool(others or other_tools)

    hub_dir = os.path.join(runtime.hf_hub_dir(), repo_slug(repo)) if repo else None
    print("remove:    %s (%s)" % (name, kind))
    print("repo:      %s" % repo)
    print("config:    remove %s.%s" % (kind + "s" if kind == "model" else "tools", name))
    if hub_dir and not keep_cache:
        print("hub cache: delete %s" % hub_dir)
    elif hub_dir:
        print("hub cache: keep (another registration uses %s)" % repo)
    if kind == "tool":
        print("venv:      delete %s" % (entry.get("venv") or paths.state_path("tools", name)))
    if not args.yes:
        print("\ndry run: nothing removed. Re-run with --yes.")
        return 0

    if kind == "model":
        del models[name]
    else:
        del tools[name]
    save_config(cfg)
    if hub_dir and not keep_cache and os.path.isdir(hub_dir):
        shutil.rmtree(hub_dir, ignore_errors=True)
    if kind == "tool":
        shutil.rmtree(entry.get("venv") or paths.state_path("tools", name), ignore_errors=True)
    notify_gateway(cfg)
    print("removed %s '%s'" % (kind, name))
    return 0

