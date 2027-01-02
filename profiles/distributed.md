# Profile: distributed (multi-GPU isolation & networked nodes)

Use this configuration when you want either:

1. **Same-machine multi-GPU isolation** (2, 3, 4, or 8 GPUs, homogeneous or mixed VRAM) with explicit `slots[].gpus` pinning and `max_replicas` load distribution,
2. **A Mode A networked cluster** where one coordinator `locaility-gateway` dispatches distinct models or replicas across local GPUs and one or more remote machines running `locaility-node`, or
3. **Mode B cross-node model sharding** (`slots[].shard_nodes`) where one oversized GGUF model larger than any single machine's VRAM is split across `local` and `1..N` `locaility-node` workers automatically over an authenticated ChaCha20-Poly1305 AEAD tunnel on port `18770` (zero extra firewall ports).

See [docs/distributed.md](../docs/distributed.md) for the full architecture, security model, and verification playbook.

## Install and start

1. Install LocAIlity (building or downloading the standalone Rust `locaility-gateway` binary) on each machine, choosing `multi-gpu`, `llamacpp-single`, or `mlx-apple` per host as appropriate. Check `locaility rules check` on each host.
2. On each worker machine, set a shared token (and signing key) and start `locaility-node` (or provision from the coordinator with `locaility node add worker-a --ssh ops@198.51.100.20`, which configures `node.allowed_coordinators` automatically):
   ```sh
   export LOCAILITY_NODE_TOKEN="replace-with-random-secret"
   locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20 \
     --allow-coordinator <coordinator-host-uuid-or-lan-cidr>
   ```
3. On the coordinator machine, export the same `LOCAILITY_NODE_TOKEN`, add `nodes` and `"node"` / `"gpus"` / `"shard_nodes"` fields to `config.json` (or inspect `locaility plan` for the `pooled-sharded` layout), and start the coordinator gateway (`llm-use gateway start`).

## Security note

Coordinator-to-worker traffic (`locaility-node` control calls, HMAC-SHA256 request signatures, and Mode B `Upgrade: locaility-rpc-v1` ChaCha20-Poly1305 AEAD shard tunnels) authenticates via environment-only secrets (`LOCAILITY_NODE_TOKEN` / `LOCAILITY_NODE_SIGNING_KEY`). Upstream `rpc-server` has no built-in authentication and is never bound to a LAN interface: `locaility-node` binds `rpc-server` strictly to `127.0.0.1` on the worker after verifying Bearer + HMAC signatures, a private LAN/WireGuard/Tailscale peer IP, a non-empty `--allow-coordinator` (`node.allowed_coordinators`) allowlist, and the `node_busy` host/GPU guard. Run distributed nodes only on a trusted private LAN or WireGuard/Tailscale overlay, and never expose worker ports to untrusted networks. As with single-machine setups, always ask the user before downloading any model on any node, regardless of size.

## Sample Mode B coordinator config (`llama.cpp` RPC cross-node sharding + Mode A coexistence)

```json
{
  "runtime": "llamacpp",
  "host": "127.0.0.1",
  "backend_port": 18766,
  "gateway": {
    "enabled": true,
    "host": "127.0.0.1",
    "port": 18765
  },
  "nodes": {
    "worker-a": {
      "url": "http://198.51.100.20:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "allow_plaintext": true,
      "timeout_s": 900
    }
  },
  "slots": [
    {
      "name": "local-gpu",
      "node": "local",
      "role": "general",
      "memory_gib": 20.4,
      "max_concurrency": 2
    },
    {
      "name": "worker-a-gpu",
      "node": "worker-a",
      "role": "triage",
      "memory_gib": 13.6,
      "max_concurrency": 2
    },
    {
      "name": "cluster-sharded",
      "node": "local",
      "role": "reasoning",
      "memory_gib": 34.0,
      "max_concurrency": 1,
      "shard_nodes": ["local", "worker-a"],
      "allow_cpu_shards": false
    }
  ],
  "models": {
    "fast-coder-24b": {
      "source": "your-org/your-24b-coder.gguf",
      "memory_gib": 16.0,
      "context": 32768,
      "roles": ["code"]
    },
    "sharded-70b": {
      "source": "your-org/your-70b-q3_k_m.gguf",
      "memory_gib": 32.0,
      "context": 32768,
      "roles": ["reasoning"]
    }
  }
}
```

## Sample Mode A coordinator config (multi-GPU `vllm` scale-out)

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
