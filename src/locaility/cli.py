# src/locaility/cli.py
"""locaility: installer and helper commands for the LocAIlity.

  locaility detect [--json]                      show detected hardware and the chosen profile
  locaility plan [--json] [--profile P]          show model slot layouts that fit this machine
  locaility install [options]                    detect, pick a layout, write config, link scripts, write rule files
  locaility update [install options]             update an existing install, keeping the saved layout and iteration level
  locaility version [--json]                     repository version and installed version
  locaility update-check [--json] [--force]      daily update check (at most once per day unless --force)
  locaility review-packet [--base REF] [--out PATH] [--risk]  compact markdown review packet for the cloud pass
  locaility monitor around <time> [--before SECS] [--after SECS] [--json]
                                                  samples, events, and peaks around a time
  locaility monitor events [--limit N] [--json]  recent OOM/crash events, newest first
  locaility monitor status [--json]              latest sample, latest event, and config
  locaility energy [status] [--range R] [--json]  latest reading, range summary, and hint
  locaility energy history [--range R] [--json] stored energy samples, newest first
  locaility --version                            same as locaility version
  locaility rules list                           platforms, targets, and whether each is detected
  locaility rules check   [--platform ID]... [--all] [--project DIR] [--iteration-level LEVEL] [--max-rounds N] [--json]
  locaility rules install [--platform ID]... [--all] [--project DIR] [--iteration-level LEVEL] [--max-rounds N] [--dry-run]
  locaility rules remove  [--platform ID]... [--all] [--project DIR] [--dry-run]

install options:
  --layout ID         choose a planner layout without prompting (see locaility plan)
  --profile P         override the detected profile (llamacpp-single, multi-gpu, mlx-apple, cpu)
  --runtime R         override the runtime (llamacpp, vllm, sglang, mlx)
  --context N         context length the planner sizes for (default 32768)
  --platform ID       only these rule platforms (repeatable); default: every detected platform
  --iteration-level L how far local models go before a cloud model: single (1), iterate (2, default), local-only (3)
  --max-rounds N      max local fix rounds for the iterate level (default 5)
  --gateway MODE      gateway implementation: rust (default), python, auto
  --install-rust      consent to install the Rust toolchain with rustup at user level, without asking
  --no-build          skip the gateway build; same as --gateway python
  --no-rules          skip rule files      --no-link   skip linking scripts into --bin-dir
  --bin-dir DIR       where to link launchers (default ~/.local/bin)
  --resources P       resource reserve preset: dedicated (minimal), shared (default), or light
  --yes               accept defaults without prompting
  --dry-run           print what would change and write nothing

The gateway is built from source on your machine (gateway/, cargo build --release --locked) when a
Rust toolchain is available; the installer asks before installing Rust with rustup, and falls back
to the Python prototype when the build is skipped, declined, or fails. The installer never downloads
models. Every rule file is backed up before it changes, and only the marked block is replaced, so
re-running is safe.
"""
import argparse
import json
import os
import shlex
import subprocess
import sys

from . import gateway_build, hardware, monitor, paths, planner, review_packet, rules_render, version

PROFILES = ("llamacpp-single", "multi-gpu", "mlx-apple", "cpu")
LAUNCHERS = ("locaility", "llm-use", "llm-ask", "llm-find", "locaility-gateway", "locaility-node")
DEFAULT_GATEWAY = "rust"


def out(msg=""):
    print(msg)


def detect_info():
    """Hardware info. LOCAILITY_HARDWARE_JSON points at a saved detect result (tests, remote planning)."""
    fake = os.environ.get("LOCAILITY_HARDWARE_JSON")
    if fake:
        with open(fake, encoding="utf-8") as f:
            info = json.load(f)
        info.setdefault("gpu_count", len([g for g in info.get("gpus", []) if g.get("vendor") in ("nvidia", "amd")]))
        if "profile" not in info:
            info["profile"], info["reasons"] = hardware.choose_profile(info)
        return info
    return hardware.detect()


def load_platforms():
    return paths.load_json(paths.kit_path("rules", "platforms.json"))["platforms"]


def rules_text(level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS):
    with open(paths.kit_path("rules", "local-first.md"), encoding="utf-8") as f:
        return rules_render.render_level(f.read(), level, max_rounds)


def saved_rules_choice():
    """(level, max_rounds) stored in config.json under "rules", or the defaults."""
    cfg = paths.load_json(paths.config_path(), {}) or {}
    rules = cfg.get("rules") if isinstance(cfg.get("rules"), dict) else {}
    level, rounds = rules_render.DEFAULT_LEVEL, rules_render.DEFAULT_MAX_ROUNDS
    try:
        level = rules_render.normalize_level(rules.get("iteration_level", rules_render.DEFAULT_LEVEL))
    except ValueError:
        pass
    saved = rules.get("max_rounds")
    if isinstance(saved, int) and not isinstance(saved, bool) and saved >= 1:
        rounds = saved
    return level, rounds


def resolve_rules_choice(args):
    """(level, max_rounds) for a rules command: flags first, then saved config, then defaults."""
    level, rounds = saved_rules_choice()
    if getattr(args, "iteration_level", None) is not None:
        level = args.iteration_level
    if getattr(args, "max_rounds", None) is not None:
        rounds = args.max_rounds
    return level, rounds


def ask_iteration_level():
    """Interactive pick of the iteration level; invalid answers re-ask."""
    while True:
        ans = ask("Iteration level (1 single, 2 iterate, 3 local-only)", rules_render.DEFAULT_LEVEL)
        try:
            return rules_render.normalize_level(ans)
        except ValueError:
            out("  not a valid level; try again")


def ask_max_rounds():
    """Interactive pick of the max local fix rounds; invalid answers re-ask."""
    while True:
        ans = ask("Max local fix rounds", rules_render.DEFAULT_MAX_ROUNDS)
        try:
            n = int(ans)
        except ValueError:
            out("  not a number; try again")
            continue
        if n < 1:
            out("  must be 1 or more; try again")
            continue
        return n


def is_detected(p):
    if not p.get("detect"):
        return True
    return any(os.path.exists(os.path.expanduser(d)) for d in p["detect"])


def select_platforms(ids, all_platforms):
    plats = load_platforms()
    known = {p["id"] for p in plats}
    bad = [i for i in ids or [] if i not in known]
    if bad:
        raise SystemExit("unknown platform(s): %s (see: locaility rules list)" % ", ".join(bad))
    if ids:
        return [p for p in plats if p["id"] in ids]
    if all_platforms:
        return plats
    return [p for p in plats if is_detected(p)]


def _rule_target(p, project=None):
    """Return (target_path, fmt) for a platform, or (None, None) when global rules live in app settings."""
    if project:
        rel = ".cursor/rules/local-first.mdc" if p["id"] == "cursor" else "AGENTS.md"
        return os.path.join(project, rel), ("mdc" if p["id"] == "cursor" else "md")
    if not p.get("target"):
        return None, None
    return os.path.expanduser(p["target"]), p.get("format", "md")


def write_rules(plats, dry_run, project=None,
                level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS):
    text = rules_text(level, max_rounds)
    results = []
    for p in plats:
        target, fmt = _rule_target(p, project)
        if not target:
            out("  skip  %-12s %s" % (p["id"], p.get("notes", "no global file")))
            continue
        try:
            r = rules_render.write_target(target, text, fmt=fmt, dry_run=dry_run)
        except rules_render.BlockError as e:
            out("  ERROR %-12s %s: %s (fix the markers by hand)" % (p["id"], target, e))
            continue
        results.append(r)
        extra = ("  backup: " + r["backup"]) if r.get("backup") else ""
        out("  %-9s %-12s %s%s" % (("would " if dry_run and r["action"] != "unchanged" else "") + r["action"],
                                   p["id"], target, extra))
        if p["id"] == "aider":
            out("            add to ~/.aider.conf.yml:  read: [%s]" % p["target"])
        if project and p["id"] != "cursor":
            break  # one project AGENTS.md covers every AGENTS.md-aware tool
    return results


def check_rules(plats, project=None,
                level=rules_render.DEFAULT_LEVEL, max_rounds=rules_render.DEFAULT_MAX_ROUNDS,
                as_json=False):
    """Check whether rule files match the rendered rules. Returns 0 if up to date, 1 if stale/missing/error."""
    text = rules_text(level, max_rounds)
    entries = []
    stale = []
    for p in plats:
        target, fmt = _rule_target(p, project)
        if not target:
            entries.append({"id": p["id"], "target": None, "status": "skip",
                            "notes": p.get("notes", "no global file")})
            if not as_json:
                out("  skip    %-12s %s" % (p["id"], p.get("notes", "no global file")))
            continue
        try:
            r = rules_render.write_target(target, text, fmt=fmt, dry_run=True)
            status = {"unchanged": "ok", "create": "missing", "update": "stale"}.get(r["action"], r["action"])
            entry = {"id": p["id"], "target": target, "status": status}
        except rules_render.BlockError as e:
            status = "error"
            entry = {"id": p["id"], "target": target, "status": "error", "error": str(e)}
        entries.append(entry)
        if status != "ok":
            stale.append(entry)
        if not as_json:
            detail = (" (%s)" % entry["error"]) if status == "error" else ""
            out("  %-7s %-12s %s%s" % (status, p["id"], target, detail))
        if project and p["id"] != "cursor":
            break
    ok = not stale
    if as_json:
        out(json.dumps({"ok": ok, "level": level, "max_rounds": max_rounds,
                        "stale": stale, "results": entries}, indent=2))
    else:
        checked = sum(1 for e in entries if e["status"] != "skip")
        if ok:
            out("all %d rule file(s) up to date (level: %s, max_rounds: %d)" % (checked, level, max_rounds))
        else:
            out("%d rule file(s) need updating; run: locaility rules install" % len(stale))
    return 0 if ok else 1


def remove_rules(plats, dry_run, project=None):
    for p in plats:
        target, _ = _rule_target(p, project)
        if not target or not os.path.exists(target):
            continue
        r = rules_render.remove_target(target, dry_run=dry_run)
        out("  %-9s %-12s %s" % (("would " if dry_run and r["action"] != "unchanged" else "") + r["action"], p["id"], target))


def ask(prompt, default):
    if not sys.stdin.isatty():
        return default
    try:
        ans = input("%s [%s]: " % (prompt, default)).strip()
    except EOFError:
        return default
    return ans or default


def ask_yes_no(prompt):
    """Yes/no question with a No default; non-interactive stdin answers No."""
    if not sys.stdin.isatty():
        return False
    try:
        ans = input("%s [y/N]: " % prompt).strip().lower()
    except EOFError:
        return False
    return ans in ("y", "yes")


def build_config(existing, info, profile, option, runtime=None):
    cfg = dict(existing or {})
    if runtime:
        cfg["runtime"] = runtime
    elif not (cfg.get("profile") == profile and cfg.get("runtime")):
        cfg["runtime"] = option["runtime"]
    cfg["profile"] = profile
    cfg.setdefault("host", "127.0.0.1")
    cfg.setdefault("backend_port", 18766)
    gw = dict(cfg.get("gateway") or {})
    for k, v in (("enabled", True), ("host", "127.0.0.1"), ("port", 18765), ("queue_timeout_s", 600),
                 ("max_queue", 64), ("load_timeout_s", 900), ("admin_token_env", "LOCAILITY_ADMIN_TOKEN")):
        gw.setdefault(k, v)
    cfg["gateway"] = gw
    cfg["layout"] = {"id": option["id"], "name": option["name"], "context": option["context"],
                     "examples": option["examples"]}
    cfg["slots"] = planner.build_slots(option)
    cfg.setdefault("models", {})
    if profile == "cpu" and "threads" not in cfg:
        cfg["threads"] = max(1, int(info.get("cpu_count") or 2) - 2)
    return cfg


def ask_gateway_mode():
    """Interactive pick of gateway implementation; Rust is the enforced default, Python is backup."""
    out("\nGateway implementation (Rust is the default; Python is backup only):")
    out("  1. rust (default): build the Rust binary from source (lowest memory and CPU)")
    out("  2. python: Python backup gateway")
    ans = ask("Choose a gateway implementation", "1").strip().lower()
    return "python" if ans in ("2", "python") else "rust"


def resolve_gateway_mode(args):
    """Effective gateway mode for install: --no-build or --gateway wins; --yes
    uses the enforced Rust default; otherwise prompt interactively."""
    if args.no_build:
        return "python"
    if args.gateway is not None:
        return args.gateway
    return DEFAULT_GATEWAY if args.yes else ask_gateway_mode()


def link_launchers(bin_dir, dry_run):
    bin_dir = os.path.expanduser(bin_dir)
    rust_gw = os.path.join(bin_dir, gateway_build.BUILD_NAME)
    rust_gw_ready = os.path.isfile(rust_gw) and not os.path.islink(rust_gw)
    for name in LAUNCHERS:
        src = paths.kit_path("bin", name)
        dst = os.path.join(bin_dir, name)
        if name in gateway_build.MULTICALL_LINKS and rust_gw_ready and os.path.islink(dst) and os.path.realpath(dst) == os.path.realpath(rust_gw):
            out("  unchanged %s (Rust multi-call binary)" % dst)
            continue
        if os.path.islink(dst) and os.path.realpath(dst) == os.path.realpath(src):
            out("  unchanged %s" % dst)
            continue
        if name == gateway_build.BUILD_NAME and rust_gw_ready:
            out("  unchanged %s (installed Rust gateway)" % dst)
            continue
        if os.path.lexists(dst):
            out("  skip      %s (exists and is not ours)" % dst)
            continue
        out("  %s %s -> %s" % ("would link" if dry_run else "link     ", dst, src))
        if not dry_run:
            os.makedirs(bin_dir, exist_ok=True)
            os.symlink(src, dst)
    if os.path.realpath(bin_dir) not in [os.path.realpath(p) for p in os.environ.get("PATH", "").split(os.pathsep) if p]:
        out("  note: %s is not on PATH; add it in your shell profile" % bin_dir)


def cmd_detect(args):
    info = detect_info()
    if args.json:
        out(json.dumps(info, indent=2))
        return 0
    out("os: %s %s   cpu: %s (%s threads)" % (info.get("os"), info.get("arch"), info.get("cpu"), info.get("cpu_count")))
    out("ram: %.1f GiB   disk free for models: %.1f GiB" % ((info.get("ram_total_bytes") or 0) / 2**30,
                                                            (info.get("disk_free_bytes") or 0) / 2**30))
    for g in info.get("gpus", []):
        out("gpu %s: %s %s, %.1f GiB%s" % (g.get("index"), g.get("vendor"), g.get("name"),
                                           (g.get("vram_total_mib") or 0) / 1024.0, " (unified)" if g.get("unified") else ""))
    if not info.get("gpus"):
        out("gpu: none detected")
    out("profile: %s" % info.get("profile"))
    for r in info.get("reasons", []):
        out("  - " + r)
    return 0


def plan_for(args, info):
    profile = args.profile or info.get("profile") or hardware.choose_profile(info)[0]
    return profile, planner.plan_layouts(info, profile=profile, context=args.context)


def cmd_plan(args):
    info = detect_info()
    profile, options = plan_for(args, info)
    if args.json:
        out(json.dumps(options, indent=2))
    else:
        out("profile: %s\n" % profile)
        out(planner.format_options(options))
    return 0


def resolve_install_rules(args):
    """(level, max_rounds) for install: flags win; --yes uses the saved config or the
    defaults; without --yes, ask interactively."""
    level = getattr(args, "iteration_level", None)
    rounds = getattr(args, "max_rounds", None)
    if level is None:
        if args.yes:
            level, saved = saved_rules_choice()
            if rounds is None:
                rounds = saved
        else:
            level = ask_iteration_level()
    if level == "iterate" and rounds is None and not args.yes:
        rounds = ask_max_rounds()
    if rounds is None:
        _, rounds = saved_rules_choice()
    return level, rounds


def read_min_rust_version():
    """rust-version from gateway/Cargo.toml as a tuple, or None when absent."""
    try:
        with open(paths.kit_path("gateway", "Cargo.toml"), encoding="utf-8") as f:
            return gateway_build.parse_rust_version(f.read())
    except OSError:
        return None


def gateway_consent(args, cargo_ver, rustc_ver, min_ver):
    """True/False/None consent for gateway_build.decide(): --install-rust means yes;
    when the toolchain is missing or old and neither --yes nor --install-rust was
    given, ask; otherwise None (never asked)."""
    if args.install_rust:
        return True
    if args.yes:
        return None
    missing = cargo_ver is None or rustc_ver is None
    too_old = not missing and min_ver is not None and (cargo_ver < min_ver or rustc_ver < min_ver)
    if missing or too_old:
        return ask_yes_no("Rust is needed to build the gateway from source. "
                          "Install it for this user with rustup?")
    return None


class GatewayBuildFailed(Exception):
    """Raised when --gateway rust is required and the Rust build or smoke test fails."""


def save_gateway_cfg(cfg, impl, binary=None):
    """Record the gateway implementation in the config: "rust" keeps gateway.binary,
    "python" removes it."""
    gw = cfg["gateway"]
    gw["impl"] = impl
    if impl == "rust":
        gw["binary"] = binary
    else:
        gw.pop("binary", None)
    return cfg


def _existing_rust_binary(cfg):
    gw = cfg.get("gateway") or {}
    if gw.get("impl") != "rust":
        return None
    binary = gw.get("binary")
    if not binary or not os.path.isfile(binary) or not os.access(binary, os.X_OK):
        return None
    if os.path.realpath(binary) == os.path.realpath(paths.kit_path("bin", "locaility-gateway")):
        return None
    return binary


def use_python_gateway(cfg, reason, dry, warn=False):
    prefix = "  WARNING: Falling back to the Python backup gateway: " if warn else "  Using the Python backup gateway: "
    out(prefix + reason)
    save_gateway_cfg(cfg, "python")
    if dry:
        out("  would save gateway.impl=\"python\" in the config")
    else:
        paths.save_json(paths.config_path(), cfg)
    return cfg


def _handle_gateway_failure(cfg, reason, dry, required):
    if required:
        out("  ERROR: Rust gateway required (--gateway rust): %s" % reason)
        raise GatewayBuildFailed(reason)
    existing = _existing_rust_binary(cfg)
    if existing:
        out("  WARNING: %s; keeping existing Rust gateway at %s" % (reason, existing))
        return cfg
    return use_python_gateway(cfg, reason, dry, warn=True)


def build_and_install_gateway(args, cfg, dry, cargo, required=False):
    """Build gateway/ from source, smoke test the binary, install it into
    --bin-dir. Fails loudly if required (--gateway rust); otherwise keeps an
    existing Rust binary or falls back to the Python backup with a warning."""
    out("\n== Gateway")
    out("  Building the Rust gateway from source: cargo build --release --locked -j %d in gateway/"
        % gateway_build.build_jobs())
    binary = gateway_build.release_binary_path(paths.KIT_ROOT)
    dest = os.path.join(os.path.expanduser(args.bin_dir), gateway_build.BUILD_NAME)
    if dry:
        out("  would run it under nice -n 19, smoke test it, then install it to %s" % dest)
        out("  would link Rust multi-call tools (%s) -> %s" % (", ".join(gateway_build.MULTICALL_LINKS), dest))
        out("  would save gateway.impl=\"rust\" and gateway.binary=%s in the config" % dest)
        return cfg
    try:
        binary = gateway_build.build(paths.KIT_ROOT, cargo, dry)
    except gateway_build.BuildError as e:
        return _handle_gateway_failure(cfg, "the Rust build failed: %s" % e, dry, required)
    if not gateway_build.smoke_test(binary):
        return _handle_gateway_failure(cfg, "the built gateway failed its health smoke test", dry, required)
    dest = gateway_build.install_binary(binary, args.bin_dir, dry)
    save_gateway_cfg(cfg, "rust", dest)
    paths.save_json(paths.config_path(), cfg)
    out("  installed %s" % dest)
    for _, dst, status in gateway_build.link_multicall(args.bin_dir, dry, paths.kit_path("bin")):
        out("  %-9s %s (Rust multi-call)" % (status, dst))
    return cfg


def install_rust_and_build(args, cfg, dry, decision, required=False):
    """Install the Rust toolchain with rustup at user level, then build."""
    out("\n== Gateway")
    out("  %s" % decision["reason"])
    cmd = gateway_build.rustup_install_cmd()
    if dry:
        out("  would run: %s" % cmd)
        out("  then build the gateway from source, smoke test it, and install it to %s"
            % os.path.join(os.path.expanduser(args.bin_dir), gateway_build.BUILD_NAME))
        return cfg
    out("  running: %s" % cmd)
    try:
        proc = subprocess.run(shlex.split(cmd), capture_output=True, text=True, timeout=1800)
    except (OSError, subprocess.TimeoutExpired) as e:
        return _handle_gateway_failure(cfg, "the rustup install failed: %s" % e, dry, required)
    if proc.returncode != 0:
        return _handle_gateway_failure(cfg, "the rustup install failed: %s"
                                       % gateway_build.output_tail(proc.stderr or proc.stdout), dry, required)
    cargo = gateway_build.find_tool("cargo")
    if not cargo:
        return _handle_gateway_failure(cfg, "rustup finished but cargo is still not on PATH "
                                       "(looked in PATH and ~/.cargo/bin)", dry, required)
    return build_and_install_gateway(args, cfg, dry, cargo, required=required)


def install_gateway(args, cfg):
    """The "== Gateway" step: pick the implementation (Rust is the enforced
    default unless the user selects Python), build from source, and record the
    result in cfg["gateway"]. Dry run prints what would happen and runs nothing."""
    mode = resolve_gateway_mode(args)
    required = (mode == "rust")
    if mode == "python":
        out("\n== Gateway")
        return use_python_gateway(cfg, "selected as backup (--gateway python or --no-build)", args.dry_run, warn=False)
    cargo = gateway_build.find_tool("cargo")
    rustc = gateway_build.find_tool("rustc")
    cargo_ver = gateway_build.tool_version([cargo]) if cargo else None
    rustc_ver = gateway_build.tool_version([rustc]) if rustc else None
    min_ver = read_min_rust_version()
    decision = gateway_build.decide(cargo_ver, rustc_ver, min_ver, mode, gateway_consent(args, cargo_ver, rustc_ver, min_ver))
    if decision["action"] == "build":
        return build_and_install_gateway(args, cfg, args.dry_run, cargo, required=required)
    if decision["action"] == "install-rust":
        return install_rust_and_build(args, cfg, args.dry_run, decision, required=required)
    out("\n== Gateway")
    if decision["action"] == "error":
        return _handle_gateway_failure(cfg, decision["reason"], args.dry_run, required=True)
    return _handle_gateway_failure(cfg, decision["reason"], args.dry_run, required=False)


def cmd_install(args):
    dry = args.dry_run
    info = detect_info()
    profile, options = plan_for(args, info)
    if not options:
        out("no layout fits this machine (not enough memory); see profiles/%s.md" % profile)
        return 3
    out("== Hardware: profile %s" % profile)
    for r in info.get("reasons", []):
        out("  - " + r)
    out("\n== Layouts that fit, with headroom\n")
    out(planner.format_options(options))
    default = next((o["id"] for o in options if o.get("recommended")), options[0]["id"])
    before = paths.load_json(paths.config_path(), {}) or {}
    saved_layout = (before.get("layout") or {}).get("id") if isinstance(before.get("layout"), dict) else None
    if saved_layout and any(o["id"] == saved_layout for o in options):
        default = saved_layout  # an update keeps the layout the user chose
    answer = args.layout or (default if args.yes else ask("Choose a layout", default))
    try:
        option = planner.choose_layout(options, answer)
    except ValueError as e:
        out(str(e))
        return 2
    level, rounds = resolve_install_rules(args)
    existing = paths.load_json(paths.config_path(), {}) or {}
    cfg = build_config(existing, info, profile, option, args.runtime)
    cfg["rules"] = {"iteration_level": level, "max_rounds": rounds}
    if getattr(args, "resources", None):
        res = cfg.get("resources")
        if not isinstance(res, dict):
            res = {}
        res["preset"] = args.resources
        cfg["resources"] = res
        out("== Resources: preset %s%s" % (args.resources, " (dry run)" if dry else ""))
    out("\n== Config: %s (%s, %d slot(s) x %.1f GiB)" % (paths.config_path(), option["name"], option["slots"],
                                                         option["slot_memory_gib"]))
    if dry:
        out(json.dumps({k: cfg[k] for k in ("profile", "runtime", "slots", "gateway", "rules") + (("resources",) if cfg.get("resources") else ())}, indent=2))
    else:
        backup = version.backup_config()
        paths.save_json(paths.config_path(), cfg)
        out("  written" + ("  backup: " + backup if backup else ""))
    try:
        cfg = install_gateway(args, cfg)
    except GatewayBuildFailed:
        return 4
    if not args.no_link:
        out("\n== Launchers")
        link_launchers(args.bin_dir, dry)
    if not args.no_rules:
        out("\n== Rule files")
        write_rules(select_platforms(args.platform, False), dry, level=level, max_rounds=rounds)
    if not dry:
        version.record_installed(version.kit_version())
    out("\n== Version: %s%s" % (version.kit_version(), " (dry run: not recorded)" if dry else " (recorded as installed)"))
    out("\n== Iteration level: %s" % level)
    if level == "iterate":
        out("  Local models iterate until clean, up to %d fix round(s) before the cloud review." % rounds)
    out("\n== Next steps")
    if not cfg.get("models"):
        out("  Add models to %s under \"models\" (see profiles/%s.md for the format and sizing)." % (paths.config_path(), profile))
        out("  Each model's memory_gib must fit a slot. Ask before any big download.")
    out("  Start: llm-use up   Check: llm-use status   Finish: llm-use down")
    if dry:
        out("\n(dry run: nothing was written)")
    return 0


def cmd_rules(args):
    if args.action == "list":
        for p in load_platforms():
            out("%-12s %-9s %-46s %s" % (p["id"], "detected" if is_detected(p) else "-", p.get("target") or "(project only)",
                                          p["name"]))
        return 0
    plats = select_platforms(args.platform, args.all)
    if args.action == "check":
        level, rounds = resolve_rules_choice(args)
        return check_rules(plats, args.project, level=level, max_rounds=rounds, as_json=args.json)
    if args.action == "install":
        level, rounds = resolve_rules_choice(args)
        write_rules(plats, args.dry_run, args.project, level=level, max_rounds=rounds)
    else:
        remove_rules(plats, args.dry_run, args.project)
    if args.dry_run:
        out("(dry run: nothing was written)")
    return 0


def _level_arg(value):
    """argparse type wrapper so a bad --iteration-level is reported by argparse."""
    try:
        return rules_render.normalize_level(value)
    except ValueError as e:
        raise argparse.ArgumentTypeError(str(e))


def _max_rounds_arg(value):
    """argparse type wrapper: --max-rounds must be a positive integer."""
    try:
        n = int(value)
    except (TypeError, ValueError):
        raise argparse.ArgumentTypeError("--max-rounds must be a positive integer, got %r" % (value,))
    if n < 1:
        raise argparse.ArgumentTypeError("--max-rounds must be a positive integer, got %r" % (value,))
    return n


def build_parser():
    ap = argparse.ArgumentParser(prog="locaility", description="LocAIlity installer")
    ap.add_argument("--version", "-V", action="store_true", help="print the repository and installed versions")
    sub = ap.add_subparsers(dest="cmd")
    v = sub.add_parser("version")
    v.add_argument("--json", action="store_true")
    u = sub.add_parser("update-check")
    u.add_argument("--json", action="store_true")
    u.add_argument("--force", action="store_true", help="check even if it already ran today")
    d = sub.add_parser("detect")
    d.add_argument("--json", action="store_true")
    for name in ("plan", "install", "update"):
        s = sub.add_parser(name)
        s.add_argument("--profile", choices=PROFILES)
        s.add_argument("--context", type=int, default=planner.DEFAULT_CONTEXT)
        if name == "plan":
            s.add_argument("--json", action="store_true")
    for i in (sub.choices["install"], sub.choices["update"]):
        i.add_argument("--layout")
        i.add_argument("--runtime", choices=("llamacpp", "vllm", "sglang", "mlx"))
        i.add_argument("--platform", action="append", default=[])
        i.add_argument("--no-rules", action="store_true")
        i.add_argument("--no-link", action="store_true")
        i.add_argument("--bin-dir", default="~/.local/bin")
        i.add_argument("--iteration-level", type=_level_arg, metavar="LEVEL",
                       help="how far local models go before a cloud model: single (1), iterate (2, default), "
                            "local-only (3)")
        i.add_argument("--max-rounds", type=_max_rounds_arg, metavar="N",
                       help="max local fix rounds for the iterate level (default 5)")
        i.add_argument("--gateway", choices=("rust", "python", "auto"), default=None,
                       help="gateway implementation: rust (enforced default: build Rust binary from source), "
                            "python (select Python backup during install), auto (build Rust, warn and fall "
                            "back to Python if unavailable)")
        i.add_argument("--install-rust", action="store_true",
                       help="consent to install the Rust toolchain with rustup at user level, "
                            "without asking")
        i.add_argument("--no-build", action="store_true",
                       help="skip the gateway build; same as --gateway python")
        i.add_argument("--resources", choices=("dedicated", "shared", "light"),
                       help="resource reserve preset: dedicated (minimal reserve), shared (default), light")
        i.add_argument("--yes", action="store_true")
        i.add_argument("--dry-run", action="store_true")
    r = sub.add_parser("rules")
    r.add_argument("action", choices=("list", "check", "install", "remove"))
    r.add_argument("--platform", action="append", default=[])
    r.add_argument("--all", action="store_true")
    r.add_argument("--project")
    r.add_argument("--iteration-level", type=_level_arg, metavar="LEVEL",
                   help="how far local models go before a cloud model: single (1), iterate (2, default), "
                        "local-only (3)")
    r.add_argument("--max-rounds", type=_max_rounds_arg, metavar="N",
                   help="max local fix rounds for the iterate level (default 5)")
    r.add_argument("--json", action="store_true")
    r.add_argument("--dry-run", action="store_true")
    rp = sub.add_parser("review-packet", help="compact markdown review packet for the cloud pass")
    rp.add_argument("--base", default="HEAD", help="base ref to diff against (default: HEAD)")
    rp.add_argument("--out", help="write the packet to PATH instead of stdout")
    rp.add_argument("--risk", action="store_true", help="ask the local model for a short risk summary")
    return ap


def cmd_version(args):
    if getattr(args, "json", False):
        out(json.dumps({"kit": version.kit_version(), "installed": version.installed_version()}))
    else:
        out(version.version_text())
    return 0


def cmd_update_check(args):
    result = version.update_check(force=args.force)
    out(json.dumps(result) if args.json else result["message"])
    return 0


def cmd_update(args):
    """Update an existing install: same steps as install, keeping saved choices."""
    before = paths.load_json(paths.config_path(), None)
    if not before:
        out("no existing install found; running install")
    inst = version.installed_version()
    out("== Update: installed %s, repository %s" % (inst or "unknown", version.kit_version()))
    args.yes = True  # keep the saved layout and iteration level without prompting
    return cmd_install(args)


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    # monitor takes a raw argv (time specs like "-10m" start with a dash and
    # argparse would reject them), so dispatch it before parse_args.
    if argv and argv[0] == "monitor":
        return monitor.cmd_monitor(argv[1:])
    if argv and argv[0] == "energy":
        from . import energy
        return energy.cmd_energy(argv[1:])
    args = build_parser().parse_args(argv)
    if args.version or args.cmd == "version":
        return cmd_version(args)
    if args.cmd == "update-check":
        return cmd_update_check(args)
    if args.cmd == "update":
        return cmd_update(args)
    if not args.cmd:
        print(__doc__.strip())
        return 0
    try:
        return {"detect": cmd_detect, "plan": cmd_plan, "install": cmd_install, "rules": cmd_rules,
                "review-packet": review_packet.cmd_review_packet}[args.cmd](args)
    except paths.ConfigError as e:
        print("locaility: %s" % e, file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
