# Profile: distributed (multi-GPU isolation & networked nodes)

Use this configuration when you want either:

1. **Same-machine multi-GPU isolation** (2, 3, 4, or 8 GPUs, homogeneous or mixed VRAM) with explicit `slots[].gpus` pinning and `max_replicas` load distribution, or
2. **A networked cluster** where one coordinator `locaility-gateway` dispatches across local GPUs and one or more remote machines running `locaility-node`.

See [docs/distributed.md](../docs/distributed.md) for the full architecture, security model, and verification playbook.

## Install and start

1. Install LocAIlity (version `0.4.1+`, building the Rust `locaility-gateway` by default) on each machine, choosing `multi-gpu`, `llamacpp-single`, or `mlx-apple` per host as appropriate. Check `locaility rules check` on each host.
2. On each worker machine, set a shared token and start `locaility-node`:
   ```sh
   export LOCAILITY_NODE_TOKEN="replace-with-random-secret"
   locaility-node --host 0.0.0.0 --port 18770 --advertise-host <worker-ip-or-tailscale-host>
   ```
3. On the coordinator machine, export the same `LOCAILITY_NODE_TOKEN`, add `nodes` and `"node"` / `"gpus"` fields to `config.json`, and start the coordinator gateway (`llm-use gateway start`).

## Security note

Coordinator-to-worker traffic (`locaility-node` control calls and proxied inference requests) uses plain HTTP authenticated by a shared bearer token (`LOCAILITY_NODE_TOKEN`). Run distributed nodes only on a trusted private LAN, or wrap the traffic in TLS (reverse proxy), WireGuard/Tailscale, or an SSH tunnel. Never expose plain HTTP worker ports to untrusted networks. As with single-machine setups, always ask the user before downloading any model on any node, regardless of size.

## Sample coordinator config

```json
{
  "runtime": "vllm",
  "host": "127.0.0.1",
  "backend_port": 18766,
  "gateway": {
    "enabled": true,
    "host": "127.0.0.1",
    "port": 18765
  },
  "nodes": {
    "h100-worker": {
      "url": "http://198.51.100.20:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "timeout_s": 900
    }
  },
  "slots": [
    {
      "name": "slot1",
      "node": "local",
      "gpus": [0, 1],
      "role": "general",
      "memory_gib": 136.0,
      "max_concurrency": 8,
      "tensor_parallel_size": 2
    },
    {
      "name": "slot2",
      "node": "h100-worker",
      "gpus": [0, 1],
      "role": "general",
      "memory_gib": 136.0,
      "max_concurrency": 8,
      "tensor_parallel_size": 2
    }
  ],
  "models": {
    "large-general": {
      "source": "your-org/your-70b-model",
      "memory_gib": 120.0,
      "context": 32768,
      "max_replicas": 2,
      "roles": ["general"]
    },
    "local-only-coder": {
      "source": "your-org/your-coder-model",
      "memory_gib": 100.0,
      "context": 32768,
      "pin": ["slot1"],
      "roles": ["code"]
    }
  }
}
```
