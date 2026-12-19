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
