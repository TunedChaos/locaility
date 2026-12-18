# src/locaility/llm_find.py
"""llm-find: workload-based model finder and downloader.

  llm-find status [--json]                     machine budgets, slots, download state
  llm-find installed [--json]                 configured models and tools, installed or not
  llm-find caps [--json]                      capability catalog and who covers it
  llm-find need <words...> [--limit N] [--all] [--json] [--gated] [--max-gb X] [--explain]
  llm-find get <repo> --capability CAP [--quant Q] [--name N] [--ctx N] [--slot S]
             [--agent A] [--download] [--now] [--schedule] [--max-gb X]
             [--include GLOB] [--pip PKGS] [--python VER] [--run CMD]
  llm-find remove NAME [--yes]                remove an entry llm-find added
  llm-find pending [--json]                   queued downloads
  llm-find run-pending [--force] [--json]     run the oldest pending download"""

import argparse
import os
import sys

from .finder.actions import (derive_name, downloads_db, gguf_files, hf_cmd, log_download,
                             name_taken, notify_gateway, pending_rows, queue_pending, quant_size,
                             register_gguf, register_tool, repo_slug, tool_cmds, tool_files,
                             verify_files)
from .finder.commands import (cmd_caps, cmd_get, cmd_installed, cmd_need, cmd_pending,
                              cmd_remove, cmd_run_pending, cmd_status)
from .finder.hf import (build_candidate, fetch_details, fit_flag, find_candidates, model_caps,
                        popularity_score, providers, quant_groups, pick_quant, rank_score,
                        recency_score, resolve, search_models, tool_installed, tool_size)
from .finder.state import (DEFAULT_DISK_MARGIN_GIB, DEFAULT_LARGE_GIB, DEFAULT_QUIET_HOURS,
                           FindError, acquire_lock, backup_config_once, download_lock_held,
                           download_lock_path, finder_cfg, fmt_gib, in_window, load_catalog,
                           load_raw_config, machine, models_of, parse_window, release_locks,
                           save_config, tools_of)

__all__ = [
    "DEFAULT_DISK_MARGIN_GIB", "DEFAULT_LARGE_GIB", "DEFAULT_QUIET_HOURS", "FindError",
    "acquire_lock", "backup_config_once", "build_candidate", "cmd_caps", "cmd_get",
    "cmd_installed", "cmd_need", "cmd_pending", "cmd_remove", "cmd_run_pending", "cmd_status",
    "derive_name", "download_lock_held", "download_lock_path", "downloads_db", "fetch_details",
    "finder_cfg", "fmt_gib", "find_candidates", "fit_flag", "gguf_files", "hf_cmd",
    "in_window", "load_catalog", "load_raw_config", "log_download", "machine", "model_caps",
    "models_of", "name_taken", "notify_gateway", "parse_window", "pending_rows",
    "pick_quant", "popularity_score", "providers", "quant_groups", "quant_size",
    "queue_pending", "rank_score", "recency_score", "register_gguf", "register_tool",
    "repo_slug", "resolve", "release_locks", "save_config", "search_models", "tool_cmds",
    "tool_files", "tool_installed", "tool_size", "tools_of", "verify_files",
]


# Top-level help, identical to the Rust USAGE (a docstring would lose indentation on Python 3.13+).
USAGE = """llm-find: workload-based model finder and downloader.

  llm-find status [--json]                     machine budgets, slots, download state
  llm-find installed [--json]                 configured models and tools, installed or not
  llm-find caps [--json]                      capability catalog and who covers it
  llm-find need <words...> [--limit N] [--all] [--json] [--gated] [--max-gb X] [--explain]
  llm-find get <repo> --capability CAP [--quant Q] [--name N] [--ctx N] [--slot S]
             [--agent A] [--download] [--now] [--schedule] [--max-gb X]
             [--include GLOB] [--pip PKGS] [--python VER] [--run CMD]
  llm-find remove NAME [--yes]                remove an entry llm-find added
  llm-find pending [--json]                   queued downloads
  llm-find run-pending [--force] [--json]     run the oldest pending download"""


def build_parser():
    p = argparse.ArgumentParser(prog="llm-find", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("status", help="machine budgets, slots and download state")
    s.add_argument("--json", action="store_true")
    s.set_defaults(func=cmd_status)

    s = sub.add_parser("installed", help="configured models and tools, installed or not")
    s.add_argument("--json", action="store_true")
    s.set_defaults(func=cmd_installed)

    s = sub.add_parser("caps", help="capability catalog and who covers it")
    s.add_argument("--json", action="store_true")
    s.set_defaults(func=cmd_caps)

    s = sub.add_parser("need", help="resolve a workload and list fitting candidates")
    s.add_argument("words", nargs="+")
    s.add_argument("--limit", type=int, default=8)
    s.add_argument("--all", action="store_true", help="search even when already covered")
    s.add_argument("--json", action="store_true")
    s.add_argument("--gated", action="store_true", help="include gated repos")
    s.add_argument("--max-gb", type=float, default=None)
    s.add_argument("--explain", action="store_true", help="show the score parts and memory estimate")
    s.set_defaults(func=cmd_need)

    s = sub.add_parser("get", help="plan (default) or download and register")
    s.add_argument("repo")
    s.add_argument("--capability", required=True)
    s.add_argument("--quant")
    s.add_argument("--name")
    s.add_argument("--ctx", type=int)
    s.add_argument("--slot", help="register the model pinned to this slot (must fit it)")
    s.add_argument("--agent", default=os.environ.get("LOCAILITY_AGENT") or None)
    s.add_argument("--download", action="store_true", help="actually download (default is a dry run)")
    s.add_argument("--now", action="store_true", help="run a large download outside quiet hours")
    s.add_argument("--schedule", action="store_true", help="queue for the next quiet-hours window")
    s.add_argument("--max-gb", type=float, default=None)
    s.add_argument("--include", action="append", default=[], help="tool: repo-relative file(s)")
    s.add_argument("--pip", help="tool: packages to install into the venv")
    s.add_argument("--python", default="python3", help="tool: python executable")
    s.add_argument("--run", help="tool: command template registered for running it")
    s.set_defaults(func=cmd_get)

    s = sub.add_parser("remove", help="remove an entry llm-find added")
    s.add_argument("name")
    s.add_argument("--yes", action="store_true")
    s.set_defaults(func=cmd_remove)

    s = sub.add_parser("pending", help="queued downloads")
    s.add_argument("--json", action="store_true")
    s.set_defaults(func=cmd_pending)

    s = sub.add_parser("run-pending", help="run the oldest pending download")
    s.add_argument("--force", action="store_true")
    s.add_argument("--json", action="store_true")
    s.set_defaults(func=cmd_run_pending)
    return p


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if not argv or argv[0] in ("-h", "--help", "help"):
        # Same top-level help text as the Rust llm-find.
        print(USAGE)
        return 0
    args = build_parser().parse_args(argv)
    try:
        return args.func(args)
    except FindError as e:
        print("llm-find: %s" % e, file=sys.stderr)
        return e.code
    except KeyboardInterrupt:
        print("llm-find: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())