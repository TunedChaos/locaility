# Terminal UI (`locaility tui` & `llm-use top`)

LocAIlity ships a zero-dependency interactive keyboard-driven Terminal UI directly inside the single Rust binary. You can launch it from either `locaility` or `llm-use`:

```sh
locaility tui                            # interactive 3-tab terminal UI
locaility top                            # alias for locaility tui
llm-use tui                              # alias via llm-use
llm-use top                              # alias via llm-use
locaility tui --tab harnesses            # open directly on Harnesses & Secrets
locaility tui --interval 5               # refresh live telemetry every 5 seconds
locaility tui --once                     # print one plain-text snapshot and exit (script-safe)
locaility tui --once --tab harnesses     # print one 80-column harnesses/secrets snapshot
```

When `--once` is passed or `stdout` is piped (not an interactive TTY), `locaility tui` and `llm-use top` skip raw terminal mode and alternate-screen escape sequences automatically, printing a single deterministic snapshot so shell scripts and CI checks never hang.

## Interactive Tabs

Press `1`, `2`, `3`, or `Tab` at any time to switch views:

1. **`[1:Slots & Queue]`**: Live gateway `/health` status, active slot occupancy (`slot`, `model`, `state`, `in_flight`, `idle`, plus width-bounded `[SHARDED]` / `[SHARDED:EXP]` badges and per-node layer-range summaries on Mode B sharded slots), queued prompt depth, and local vs cloud token ROI summary.
2. **`[2:Models & ROI]`**: Active **Default Model** (`Auto` finds the ideal model for each task at hand), weekly remote model challenger notice (when `<state_dir>/model_intel.json` is present), and all configured local models with tier and memory budgets.
3. **`[3:Harnesses & Secrets]`**: Active **Default Harness** (`Auto` finds the ideal harness for each task at hand across all installed + wired pool members), third-party-informed uninstalled harness download recommendations, the 44-harness catalog ordered with **Installed** entries first followed by **Available to Install**, and write-only **Blind Secrets** (`secret_ref` names and backend kind only; values are never displayed).

## Keyboard Shortcuts

| Key | Scope | Action |
| --- | --- | --- |
| `1` / `2` / `3` / `Tab` | Global | Switch between `Slots & Queue`, `Models & ROI`, and `Harnesses & Secrets` |
| `j` / `k` or `Up` / `Down` | Current tab | Move selection cursor up or down |
| `x` | `Slots & Queue` | Abort active in-flight generation on the selected slot (`POST /admin/live/{slot}/cancel`) |
| `a` | `Models` or `Harnesses` | Set **Default Model** or **Default Harness** to `Auto` |
| `w` | `Harnesses` | Wire (or re-wire) the selected installed harness to the local gateway |
| `i` or `Enter` | `Harnesses` | Run interactive prerequisite + harness installation in cooked terminal mode, auto-wire on exit `0`, and return to the TUI |
| `d` | Global | Unload all active model slots (`POST /admin/unload` `{"all": true}`) |
| `r` | Global | Refresh gateway and local state snapshot immediately |
| `q` / `Esc` / `Ctrl-C` | Global | Restore terminal attributes cleanly and exit |

## Terminal Safety & Interactive Installer Handoff

- **RAII Terminal Restoration:** Raw terminal attributes (`!ICANON & !ECHO` on Unix) and alternate-screen mode (`\x1b[?1049h`) are owned by an RAII `TerminalGuard` `Drop` implementation, guaranteeing clean terminal restoration even on errors or interrupts.
- **Native Cooked-TTY Installer Handoff:** Pressing `i` on a harness in Tab 3 temporarily exits raw mode and alternate screen so interactive third-party prerequisite and harness installers (`uv`, `npm`, `cargo`, `pipx`, or OS prompts) run natively in your terminal with full prompt visibility, auto-wires the newly installed harness config on exit `0`, and returns to `locaility tui` when you press `Enter`.
- **Managing Blind Secrets from the CLI:** To add or remove named credentials used by optional intelligence feeds (`HF_TOKEN`, `ARTIFICIAL_ANALYSIS_API_KEY`) or interactive installers without writing secrets to `config.json` or `ps` argv, run:

```sh
locaility secret set HF_TOKEN            # prompts with terminal echo disabled (!ECHO)
locaility secret list                    # prints stored secret_ref names and backend only
locaility secret backends                # shows OS Keyring vs 0600 local vault availability
locaility secret delete HF_TOKEN
```
