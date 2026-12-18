# Resource reserves

The `resources` section of the state config (`config.json` in the LocAIlity state directory) decides how much RAM, VRAM, CPU and disk the kit leaves free for the rest of the machine. The capacity planner, `llm-find` budgets, the finder disk check, model loads and the llama.cpp thread count all read it. The Rust gateway and the Python backup use the same rules.

## Presets

| Preset | RAM and VRAM reserve | Disk reserve | CPU threads kept free |
| --- | --- | --- | --- |
| `dedicated` | 5%, at least 0.5 GiB | 2%, at least 5 GiB | 0 |
| `shared` (default) | 15%, at least 2 GiB | 10%, at least 20 GiB | 0 |
| `light` | 30%, at least 4 GiB | 20%, at least 40 GiB | 2 |

`dedicated` suits a machine that mostly runs local models. `shared` is the historical behavior and is used when the section is missing. `light` leaves more room when you work on the same machine.

Pick a preset at install or update time:

```
locaility install --resources dedicated
locaility update --resources light --yes
```

This writes `"resources": {"preset": "dedicated"}` and keeps any other keys in the section. An invalid preset exits 2.

## Overrides

```json
{
  "resources": {
    "preset": "shared",
    "reserved_ram": "20%",
    "reserved_vram": {"fraction": 0.1, "min_gib": 1},
    "reserved_disk": "25 GiB",
    "reserved_cpu_threads": 4
  }
}
```

Each reserve can be a number of GiB (`3`), a string with a GiB suffix (`"25 GiB"`), a percentage of the total (`"20%"`), or an object with `fraction` and `min_gib`. `reserved_cpu_threads` is a thread count. Explicit keys override the preset. A value that cannot be parsed is ignored and the preset value is kept.

## Where reserves apply

- Planning and `llm-find`: the memory budget subtracts the VRAM reserve on GPU profiles and the RAM reserve on the CPU profile.
- Finder disk check: when the `resources` section exists and `finder.disk_margin_gib` is not set explicitly, the margin is the larger of the default 30 GiB and the disk reserve.
- Model load: before loading a model, the gateway checks live free memory. If free RAM minus the model size would drop below the RAM reserve, or free VRAM minus the model size would drop below the VRAM reserve on a GPU profile, the load waits for the reserve instead of being refused right away (see below). Set `LOCAILITY_SKIP_RESERVE_CHECK` to skip this check entirely.
- CPU threads: when `reserved_cpu_threads` is above 0 and `server_args` does not already set threads, llama-server starts with `--threads` equal to the CPU count minus the reserve (at least 1).

## Reserve queueing

A load that would break the reserve queues behind a FIFO ticket list instead of failing at once. Only the head ticket re-runs the reserve check about once per second; when resources free up and the check passes, the load proceeds and the next waiter becomes the head, so loads start in arrival order and no waiter jumps the queue. The gateway logs when a load is queued, when it starts after waiting, and when it times out.

How long a load waits is set by `resources.load_queue_timeout_s` in the state config, in seconds:

```json
{
  "resources": {
    "load_queue_timeout_s": 300
  }
}
```

- When the key is unset, the gateway `queue_timeout_s` applies (default 600). Requests that go through the gateway scheduler keep their own `queue_timeout_s` deadline, so the earliest deadline wins.
- `0` restores the old behavior: a refused load fails immediately with the reserve message.
- After the timeout the load fails with an error that says it waited for the resource reserve and timed out, and includes the last reserve reason.

The dashboard shows current waiters in the Slots and Queue cards when the list is non-empty, and GET `/admin/queue` (and the WebSocket snapshot) reports them as `reserve_waiting`: a list of `{model, waited_s, reason}` in FIFO order. The Rust gateway and the Python backup behave the same way.
