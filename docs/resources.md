# Resource reserves

The `resources` section of the state config (`config.json` in the LocAIlity state directory) decides how much RAM, VRAM, CPU and disk the kit leaves free for the rest of the machine. The capacity planner, `llm-find` budgets, the finder disk check, model loads and the llama.cpp thread count all read it.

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
    "reserved_cpu_threads": 4,
    "cgroup_sandbox": true,
    "max_swap_delta_gib": 2.0
  }
}
```

Each reserve can be a number of GiB (`3`), a string with a GiB suffix (`"25 GiB"`), a percentage of the total (`"20%"`), or an object with `fraction` and `min_gib`. `reserved_cpu_threads` is a thread count. Explicit keys override the preset. A value that cannot be parsed is ignored and the preset value is kept.

## Where reserves apply

- Planning and `llm-find`: the memory budget subtracts the VRAM reserve on GPU profiles and the RAM reserve on the CPU profile.
- Finder disk check: when the `resources` section exists and `finder.disk_margin_gib` is not set explicitly, the margin is the larger of the default 30 GiB and the disk reserve.
- Model load: before loading a model, the gateway checks live free memory against the target device using `model.memory_gib` (falling back to `size_gib` when `memory_gib <= 0`, and logging a warning if both are unset). If the model exceeds physical capacity minus reserve (`need > live_total - reserve`), the load fails fast (under 1 second) with HTTP `413` (`hardware_capacity_exceeded`) and never waits `queue_timeout_s`. If the model fits physically (`need <= live_total - reserve`) but current free memory would drop below the reserve (`free < need + reserve`), the load waits in the FIFO reserve queue (see below). A load whose slot is CPU-only checks the RAM reserve alone and never waits on VRAM. Set `LOCAILITY_SKIP_RESERVE_CHECK` to skip this check entirely.
- Opt-in disk offload (`models.<name>.allow_disk_offload: true`): for oversized local GGUF/MoE models streamed from fast storage (NVMe SSD recommended), this opt-in flag bypasses strict `slots[].memory_gib` and `413 hardware_capacity_exceeded` ceilings while still honoring `device`, `pin`, and the live host RAM reserve floor so the OS stays protected from active OOM pressure. In generated `llama.cpp` `models.ini` presets it strips `no-mmap` and `mlock` and ensures `mmap = true`, logs an NVMe advisory on load, and keeps the model out of automatic `llm-use pick` selection whenever a RAM/VRAM-resident candidate qualifies.
- CPU threads: when `reserved_cpu_threads` is above 0 and `server_args` does not already set threads, llama-server starts with `--threads` equal to the CPU count minus the reserve (at least 1).

## Reserve queueing

A load that would break the reserve queues behind a FIFO ticket list instead of failing at once. Only the head ticket re-runs the reserve check about once per second; when resources free up and the check passes, the load proceeds and the next waiter becomes the head, so loads start in arrival order and no waiter jumps the queue. GPU and CPU loads queue in separate lanes: a CPU load never waits behind a blocked GPU ticket and vice versa. The gateway logs when a load is queued, when it starts after waiting, and when it times out.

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

## Live hardware capability checks

Hardware capability is checked live rather than frozen at install time:

- **Cross-platform live memory probes**: Linux reads `/proc/meminfo` plus NVIDIA/AMD VRAM probes; macOS reads `sysctl hw.memsize` / `vm_stat` plus Apple Silicon unified memory; Windows reads `GlobalMemoryStatusEx` plus existing GPU VRAM probes. When a platform metric cannot be determined, the gateway logs an explicit warning to stderr instead of silently skipping the check.
- **Physical capacity vs transient contention**: loads that cannot physically fit (`need > live_total - reserve`) abort immediately with HTTP `413` (`hardware_capacity_exceeded`) so the coordinator can fail over to another healthy node instead of stalling for `queue_timeout_s`. Loads blocked only by temporary memory usage (`need <= live_total - reserve` and `free < need + reserve`) still queue in FIFO order.
- **Short-TTL hardware profile refresh**: `hardware::cached_profile()` refreshes on a 15-second TTL instead of a process-lifetime lock, so GPU hot-plug, eGPU attach/detach, and GPU resets take effect without restarting the gateway.
- **Install, update, and doctor drift checks**: `locaility install`, `locaility update`, and `locaility doctor` probe live hardware for the local host and every configured remote node, reporting clear upgrade, downgrade (distinguishing reserve-preset headroom reductions from physical hardware loss), profile-drift, or unverified-capability warnings against configured `slots[].memory_gib` and `profile` without silently rewriting `config.json`. Plain `locaility update` preserves user-pinned slot budgets and configured remote worker slots unless `--reconfigure` (or an explicit `--layout`, `--profile`, or `--resources`) is passed.

The dashboard shows current waiters in the Slots and Queue cards when the list is non-empty, and GET `/admin/queue` (and the WebSocket snapshot) reports them as `reserve_waiting`: a list of `{model, waited_s, reason}` merged across both device lanes in arrival order.

## Device targeting and per-slot idle behavior

Slots and models can target a device class directly (issue #27), which pairs with the hybrid GPU + CPU layout in docs/profiles/hybrid-gpu-cpu.md:

```json
{
  "slots": [
    {"name": "slot1", "role": "general", "memory_gib": 13.6},
    {"name": "slot2", "role": "small", "memory_gib": 7.0, "device": "cpu", "keep_warm": true, "idle_timeout_s": 0}
  ],
  "models": {
    "general-model": {"source": "your-org/your-model-GGUF:Q4_K_M", "memory_gib": 12.5},
    "small-cpu-model": {"source": "your-org/your-small-GGUF:Q4_K_M", "memory_gib": 5.5, "device": "cpu"}
  }
}
```

- `slots[].device`: `"gpu"`, `"hybrid"`, `"cpu"`, or `"nvme"`. When unset, the slot follows the hardware profile: GPU profiles default to `"gpu"`, the `cpu` profile defaults to `"cpu"`. Explicit `"cpu"`, `"hybrid"`, and `"nvme"` slots run on isolated backend processes (`server-<slot>`) with split VRAM + RAM reserve accounting (`vram_budget_gib` / `ram_budget_gib`) and optional per-slot `runtime` (`llamacpp`, `ik_llamacpp`, `bitnet`, `ktransformers`, `airllm`), `server_bin`, and `storage_pool` bindings.
- `storage_pools`: top-level named storage pools (`{"nvme_fast": {"path": "/mnt/nvme0/models", "allow_rotational": false, "max_concurrent_streams": 1, "min_read_mb_s": 1500}}`) enforcing physical drive I/O lane serialization (1 active streamer per physical disk by default), rotational HDD refusal, opportunistic Linux user cgroups v2 sandboxing (`resources.cgroup_sandbox: true`, `MemoryHigh` + `MemorySwapMax=0` + `ionice -c2 -n7`), and live monitor swap-spike eviction (`resources.max_swap_delta_gib`, default `2.0` GiB).
- `models.<name>.device` / `execution_mode`: `"any"` (default), `"gpu"`, `"hybrid"`, `"cpu"`, or `"nvme"`, with optional `vram_need_gib`, `ram_need_gib`, `active_params_b`, `runtime`, `server_bin`, and `storage_pool`.
- `pin`: `"device:cpu"`, `"device:gpu"`, `"device:hybrid"`, or `"device:nvme"` pins a model to a device class the same way (alongside the existing `slot<N>` and `node:<name>` pins).
- `slots[].keep_warm`: `true` keeps the slot loaded forever; the idle reaper never unloads it, regardless of any timeout.
- `slots[].idle_timeout_s`: per-slot idle unload timeout in seconds. It overrides `gateway.idle_timeout_s` (default 900) for that slot, and `0` disables reaping for the slot. `keep_warm` wins over both.

A CPU-targeted load checks only the RAM reserve (see above) and queues in the CPU reserve lane, so CPU slots never wait on VRAM headroom.

## App-aware reservations and software identity cache

When `resources.app_aware` is enabled (the default), LocAIlity checks running processes against built-in creative and game-dev profiles (`blender`, `godot`, `unity`, `unreal`, `krita`, `gimp`, `davinci-resolve`, `houdini`, `obs`, `kdenlive`, `inkscape`, `darktable`) plus any overrides in `resources.app_profiles`.

To avoid false positives (such as Linux's `systemd-resolve` matching `davinci-resolve`, or `obsidian` matching `obs`), matching uses two layers:

1. **Token-boundary process matching**: pattern matching requires an exact name or a prefix followed by a delimiter (`-`, `_`, `.`) or version digit, and excludes known system daemons (`systemd-*`, `dbus-*`, `pipewire`, etc.) and system service paths (`/usr/lib/systemd/`, `/sbin/`, `/usr/sbin/`).
2. **Automatic OS reference lookup with caching**: when a candidate process has an executable path (from `/proc/<pid>/exe` on Linux), LocAIlity resolves the software's name, package, version, summary, and desktop categories automatically from local OS reference materials:
   - Freedesktop `.desktop` entries (`XDG_DATA_DIRS`, `~/.local/share/applications`, `/usr/share/applications`)
   - Package manager metadata (`pacman`, `dpkg`/`dpkg-query`, `rpm`) on Linux
   - macOS bundle `Contents/Info.plist` (`CFBundleName`, `CFBundleIdentifier`, `CFBundleShortVersionString`)

Resolved metadata is cached in `<state-dir>/app-identity-cache.json`, keyed by `(exe_path, mtime_ns, size)` (capped at 512 entries), so repeat scans are instant and invalidate automatically when an app updates. If the resolved identity belongs to a system service or an unrelated application, the candidate match is rejected; when a version is found, it is included in `app_assessment.detected` and the reservation reason (for example `blender (active, v4.3.2: +4.0 GiB RAM, +2.0 GiB VRAM)`).

Set `LOCAILITY_DISABLE_PKG_LOOKUP=1` to skip package-manager subprocess queries (useful in restricted or deterministic test environments).
