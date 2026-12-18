"""Runtime hook for the Rust gateway.

The Rust gateway (gateway/) does not reimplement process management for
llama.cpp, vLLM, SGLang, or MLX. For any runtime other than "static" it runs
this module once per load or unload:

    python3 -m locaility.runtime_hook load --config PATH --model NAME --slot SLOT
    python3 -m locaility.runtime_hook unload --config PATH --model NAME --slot SLOT
    python3 -m locaility.runtime_hook reset --config PATH

On success it prints one JSON line, for example
{"url": "http://127.0.0.1:18766", "api_model": "NAME"}, and exits 0.
On failure it prints a message to stderr and exits non-zero. Backend
processes are started in their own session, so they outlive this process.
"""

import argparse
import json
import sys

from locaility import nodes, paths, runtime
from locaility.gateway import load_gateway_config


def build_runtime(config_path):
    cfg = load_gateway_config(config_path)
    rt_cfg = json.loads(json.dumps(cfg))  # private copy; models become a list
    return runtime.get_runtime(paths.normalize_config(rt_cfg))


def _remote_client(cfg, slot_name):
    node_name = nodes.slot_node(cfg, slot_name)
    if node_name == "local":
        return None
    node_map = nodes.normalize_nodes(cfg)
    if node_name not in node_map:
        raise ValueError("slot '%s' references unknown node '%s'" % (slot_name, node_name))
    return nodes.NodeClient(node_map[node_name])


def main(argv=None):
    ap = argparse.ArgumentParser(prog="locaility.runtime_hook")
    ap.add_argument("action", choices=["load", "unload", "reset"])
    ap.add_argument("--config", required=True)
    ap.add_argument("--model")
    ap.add_argument("--slot")
    args = ap.parse_args(argv)
    try:
        if args.action == "reset":
            print(json.dumps({"ok": True}))
            return 0
        raw_cfg = load_gateway_config(args.config)
        client = _remote_client(raw_cfg, args.slot) if args.slot else None
        if args.action == "load":
            if not args.model or not args.slot:
                raise ValueError("load needs --model and --slot")
            if client is not None:
                res = client.load(
                    args.model,
                    args.slot,
                    model_spec=nodes.model_spec_for(raw_cfg, args.model),
                    slot_spec_data=nodes.slot_spec(raw_cfg, args.slot),
                )
                print(json.dumps({"url": res["url"], "api_model": res.get("api_model") or args.model}))
            else:
                rt = build_runtime(args.config)
                url = rt.load_slot(args.model, args.slot)
                print(json.dumps({"url": url, "api_model": rt.api_model(args.model)}))
        else:
            if client is not None:
                client.unload(args.model, args.slot)
            else:
                rt = build_runtime(args.config)
                rt.unload_slot(args.model, args.slot)
            print(json.dumps({"ok": True}))
        return 0
    except Exception as exc:  # report any failure as a load error to the gateway
        print("runtime_hook: %s" % exc, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
