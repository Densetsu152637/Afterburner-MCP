# Afterburner MCP

A [Model Context Protocol](https://modelcontextprotocol.io) server that exposes MSI Afterburner's hardware monitoring: GPU temperature, usage, clocks, VRAM used, fan, power and voltage, plus CPU, RAM, disk and framerate metrics when enabled. It serves the current readings and a short history.

It is read-only by default. Started with `--allow-profiles`, it can also ask Afterburner to load one of the profile slots you saved yourself. It can never set a clock, voltage, limit or fan speed of its own choosing.

It reads the `MAHMSharedMemory` mapping that Afterburner publishes for monitoring clients, as documented in Afterburner's own SDK (`SDK/Include/MAHMSharedMemory.h`). It talks MCP over stdio and opens no network socket. You don't need Afterburner's Remote Server, and nothing is exposed off the machine.

## Requirements

- Windows with MSI Afterburner running (tested with 4.6.x).
- Rust 1.82 or newer to build.

## Install

```powershell
cargo install --git https://github.com/Densetsu152637/Afterburner-MCP
```

Then register it with your MCP client. For Claude Code:

```powershell
claude mcp add --scope user afterburner -- "$env:USERPROFILE\.cargo\bin\afterburner-mcp.exe"
```

Other clients use the same command with no arguments: `afterburner-mcp.exe`.

### Allow loading saved profiles

This is off unless you add the flag. To change an existing Claude Code registration, remove it and add it again:

```powershell
claude mcp remove --scope user afterburner
claude mcp add --scope user afterburner -- "$env:USERPROFILE\.cargo\bin\afterburner-mcp.exe" --allow-profiles
```

Afterburner's program requires administrator rights. If the MCP client runs without them, which is the normal case with User Account Control on, `afterburner_apply_profile` loads nothing and returns an error that says so. The server never raises or avoids the Windows prompt. Running the MCP client as administrator lets the server start Afterburner, but then every tool of that client has administrator rights; loading the slot in Afterburner by hand is the safer choice.

## Tools

| Tool | What it returns |
| ---- | --------------- |
| `afterburner_status` | Whether monitoring is readable, the age of Afterburner's last poll, the GPUs it sees (device, family, driver, BIOS), the enabled metric names, and how much history the server holds. |
| `afterburner_readings` | Current values. Optional `metrics` (names or kinds) and `gpu` (index) filters. |
| `afterburner_history` | Time series of chosen `metrics` over the last `seconds` (1 to 600, default 60), at most `max_points` points per series (default 120, averaged into buckets), with min, max, average and last. |

Only with `--allow-profiles`:

| Tool | What it does |
| ---- | ------------ |
| `afterburner_profiles` | Read-only. Shows which slots (1 to 5) hold a saved profile, with the core and memory clock offsets and the power limit saved for each GPU. |
| `afterburner_apply_profile` | **Changes the graphics card's settings.** Asks Afterburner to load the profile saved in `slot` (1 to 5). Refuses when Afterburner is not running, or the slot is empty or cannot be read. Reports that the request was sent; it cannot confirm that the profile is active. |

Details, output shapes and edge cases: [docs/server.md](docs/server.md).

## What you can read

Only the metrics enabled on Afterburner's **Monitoring** tab exist in its shared memory. If `memory_clock` or `fan_tachometer` is missing, enable it there; `afterburner_status` lists what is enabled now. Afterburner does not report total VRAM on every card. When it does, the GPU entry carries `vram_total_mb`, and the `vram_usage` reading's `graph_range` upper bound usually matches the card's memory.

## Development

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests run against byte buffers built in the MAHM v2 layout and made-up profile files, so they need neither Windows nor Afterburner, and never start it.

## Prior art

[grAfterburner](https://github.com/RafhaanShah/grAfterburner) (Grafana) and [kMonitor](https://github.com/Danil0v3s/kMonitor) (websocket) also read Afterburner's monitoring data.

## License

MIT
