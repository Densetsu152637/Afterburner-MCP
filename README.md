# Afterburner MCP

A read-only [Model Context Protocol](https://modelcontextprotocol.io) server that exposes MSI Afterburner's hardware monitoring: GPU temperature, usage, clocks, VRAM used, fan, power and voltage, plus CPU, RAM, disk and framerate metrics when enabled. It serves the current readings and a short history.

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

## Tools

| Tool | What it returns |
| ---- | --------------- |
| `afterburner_status` | Whether monitoring is readable, the age of Afterburner's last poll, the GPUs it sees (device, family, driver, BIOS), the enabled metric names, and how much history the server holds. |
| `afterburner_readings` | Current values. Optional `metrics` (names or kinds) and `gpu` (index) filters. |
| `afterburner_history` | Time series of chosen `metrics` over the last `seconds` (1 to 600, default 60), at most `max_points` points per series (default 120, averaged into buckets), with min, max, average and last. |

Details, output shapes and edge cases: [docs/server.md](docs/server.md).

## What you can read

Only the metrics enabled on Afterburner's **Monitoring** tab exist in its shared memory. If `memory_clock` or `fan_tachometer` is missing, enable it there; `afterburner_status` lists what is enabled now. Afterburner does not report total VRAM on every card. When it does, the GPU entry carries `vram_total_mb`, and the `vram_usage` reading's `graph_range` upper bound usually matches the card's memory.

## Development

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests run against byte buffers built in the MAHM v2 layout, so they need neither Windows nor Afterburner.

## Prior art

[grAfterburner](https://github.com/RafhaanShah/grAfterburner) (Grafana) and [kMonitor](https://github.com/Danil0v3s/kMonitor) (websocket) also read Afterburner's monitoring data.

## License

MIT
