# Energy tracking

LocAIlity records GPU and CPU power, integrates it into kWh, and can compare
draw against local generation such as solar or a battery.

## CPU watts without root

CPU watts come from the RAPL powercap counters
(`/sys/class/powercap/intel-rapl:*/energy_uj`). On many Linux systems those
files are readable only by root. When they cannot be read and
`energy.cpu_estimate` is true (the default), LocAIlity estimates CPU watts
from CPU utilization:

    estimate = budget * (0.15 + 0.85 * cpu_utilization)

The budget is `energy.cpu_tdp_w` when set, otherwise a RAPL package power
limit when that is readable, otherwise 65 W. Set `cpu_tdp_w` to your CPU's
package power limit for a closer estimate.

Estimated samples are marked with `"cpu_estimated": true` in
`/admin/energy`, the dashboard labels them "cpu now (estimated)", and
`locaility energy status` prints a note. Set `energy.cpu_estimate` to false
to leave CPU watts empty instead.

### Optional: real RAPL readings without root

This is opt-in and needs administrator rights. LocAIlity never changes system
permissions itself.

A udev rule can grant read access to the energy counters for a group, for
example a group named `powercap`:

    sudo groupadd -f powercap
    sudo usermod -aG powercap "$USER"
    echo 'SUBSYSTEM=="powercap", KERNEL=="intel-rapl:*", RUN+="/bin/chgrp powercap /sys%p/energy_uj", RUN+="/bin/chmod g+r /sys%p/energy_uj"' | sudo tee /etc/udev/rules.d/99-rapl-readable.rules
    sudo udevadm control --reload
    sudo udevadm trigger --subsystem-match=powercap

Log out and back in so the new group membership applies. Only grant this to
users you trust: high-resolution power readings can leak information about
what a machine is doing.

## Ranges

`today` starts at local midnight in the system timezone. `24h`, `7d`, and
`30d` are rolling windows.

## Surplus windows and scheduling

When a generation source is configured and the latest fresh sample shows net
draw above `energy.surplus_threshold_w`, the scheduler holds new model loads
until a surplus window appears. The hold ends after
`energy.surplus_max_wait_s` seconds (default 300), so loads are never
starved. Requests for a model that is already loaded are not held. Without
generation data, or with `energy.prefer_surplus_windows` set to false,
scheduling is unchanged.

## Config keys

| Key | Default | Meaning |
|---|---|---|
| `energy.enabled` | true | Run the energy sampler |
| `energy.interval_s` | 10 | Seconds between samples |
| `energy.retention_days` | 31 | Days of samples to keep |
| `energy.cost_per_kwh` | unset | Price used for cost estimates |
| `energy.currency` | USD | Currency label |
| `energy.generation` | unset | File or URL with a local generation reading |
| `energy.surplus_threshold_w` | 0 | Net watts at or below this count as surplus |
| `energy.cpu_estimate` | true | Estimate CPU watts when RAPL is unreadable |
| `energy.cpu_tdp_w` | detect | CPU power budget for the estimate |
| `energy.prefer_surplus_windows` | true | Hold new model loads outside surplus windows |
| `energy.surplus_max_wait_s` | 300 | Longest hold for a surplus window |
| `energy.ups.enabled` | false | Enable optional UPS wall-power telemetry and on-battery protection |
| `energy.ups.provider` | `auto` | UPS backend: `nut`, `upower`, or `auto` (tries NUT, then upower) |
| `energy.ups.target` | unset | NUT target (`ups@host`, e.g. `ups@localhost`) or UPower device path |
| `energy.ups.unload_on_battery` | true | Automatically unload local models and defer new GPU loads on battery |
| `energy.ups.on_battery_grace_s` | 8 | Debounce seconds on battery before unloading (ignores short voltage sags) |
| `energy.ups.low_battery_pct` | 20 | Battery percentage threshold for immediate unload (also triggers on NUT `LB`) |
| `energy.ups.resume_min_battery_pct` | unset | Minimum battery charge (%) required after returning to line power (`OL`) before allowing new GPU loads |

## Optional UPS wall-power telemetry and on-battery protection

When a machine runs on a USB HID UPS, enabling `energy.ups` provides two capabilities:

1. **Whole-system wall-plug wattage**: Reads real wall draw from NUT (`ups.realpower`, falling back to `ups.load * ups.realpower.nominal / 100.0` when only load percent and nominal watts are exposed) or `upower` (`energy-rate`). Wall wattage is recorded alongside component GPU/CPU watts in `energy_samples` (`wall_w`, `wall_wh`), integrated into `wall_kwh` and `wall_cost` in `/admin/energy`, preferred for net power when present, and displayed in `locaility energy status` and the dashboard Energy card (completely hidden when UPS is disabled).
2. **On-battery model auto-unload**: Monitors `OL` (on line) vs `OB` (on battery) state. Brief transfers shorter than `on_battery_grace_s` (default 8 seconds) are ignored. Once sustained on battery, LocAIlity unloads loaded local models (draining in-flight requests gracefully unless NUT reports `LB` or battery drops to/below `low_battery_pct`, which triggers an immediate unload), emits `energy.ups_on_battery`, and defers or rejects new local GPU loads until line power returns (`OL`) and optional `resume_min_battery_pct` is met, then emits `energy.ups_on_line`.

### Example `config.json`

```json
"energy": {
  "enabled": true,
  "cost_per_kwh": 0.16,
  "ups": {
    "enabled": true,
    "provider": "auto",
    "target": "ups@localhost",
    "unload_on_battery": true,
    "on_battery_grace_s": 8,
    "low_battery_pct": 20,
    "resume_min_battery_pct": 50
  }
}
```

### Setting up NUT (`upsc`) on Linux

Install `nut` (`nut-client` + `nut-server` with `usbhid-ups`), configure `/etc/nut/ups.conf` for your USB HID UPS, start `nut-driver` and `nut-server`, and verify with:

```sh
upsc ups@localhost
```

Look for `ups.status` (`OL` / `OB` / `OB LB`), `battery.charge`, and either `ups.realpower` or both `ups.load` and `ups.realpower.nominal`. Set `energy.ups.provider` to `"nut"` (or `"auto"`) and `energy.ups.target` to `"ups@localhost"`.

### Setting up `upower` on Linux

If UPower already exposes your USB UPS without NUT, list devices and inspect the UPS object:

```sh
upower -e
upower -i /org/freedesktop/UPower/devices/ups_hiddev0
```

Set `energy.ups.provider` to `"upower"` (or `"auto"`). Leaving `energy.ups.target` unset picks the first `/ups_` device automatically, or pass the exact UPower object path.

### Offline testing

Set `LOCAILITY_TEST_UPS` to a JSON object such as `{"state":"OB","wall_w":145.0,"battery_pct":82.0,"low_battery":false}` to test on-battery transitions and wall-power reporting without physical UPS hardware.
