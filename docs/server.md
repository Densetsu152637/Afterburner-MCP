# How the server works

## Data source

MSI Afterburner publishes its monitoring data in a named file mapping, `MAHMSharedMemory`, in the layout its SDK defines (`SDK/Include/MAHMSharedMemory.h`, version 2.x):

- a 32-byte header: signature `MAHM`, version, sizes and counts, and the Unix time of the last poll;
- one entry per enabled monitoring source: name, units, current value, graph limits, flags, a GPU field and a source ID;
- one entry per GPU: PCI ID, family, device name, driver, BIOS and memory size.

The server opens the mapping with `FILE_MAP_READ` on every read. It never writes to the mapping, and it holds the mapping open only while copying it. It checks the header, sizes the copy from the header, and checks that size against the committed, readable size `VirtualQuery` reports. Every size is re-validated, so a copy can never read out of bounds. Afterburner can write during the copy, so one value may come from a newer poll than another; if it rewrites its entry list mid-copy (you changed the enabled sources), one reading can pair a name with another source's value until the next call. When the copy comes out shorter than its own header says (the mapping grew between the header read and the full copy), the read is retried once.

Parsing rejects:

- a missing mapping: Afterburner is not running;
- a mapping whose pages are not committed and readable (not Afterburner's);
- an uninitialised signature;
- the `0xDEAD` signature Afterburner sets while closing;
- a major version other than 2;
- entry counts over 4096 entries or 64 GPUs;
- entry sizes smaller than the v2 structures;
- buffers shorter than the header claims.

Larger entry sizes from future minor versions are accepted, and only the v2 fields are read.

## Metric identity

Each reading carries:

- `name`: Afterburner's source name, such as `GPU temperature` or `HDD2 usage`;
- `kind`: a stable name for the source ID from the SDK, such as `gpu_temperature`, `vram_usage` (Afterburner's "Memory usage") or `plugin_disk`; `unknown` for IDs the SDK does not list;
- `gpu` for per-GPU sources, `instance` for monitoring-plugin sources (such as the disk number), and neither for machine-wide sources. This is decided by source ID, not the raw GPU field, because Afterburner sets that field to 0 for some machine-wide sources (RAM usage among them);
- `value`: `null` when Afterburner marks the value unavailable (`FLT_MAX`), for example framerate with no 3D application running;
- `graph_range`: Afterburner's graph limits, when it sets them.

Text fields are decoded as Latin-1 (Afterburner writes the ANSI code page; the degree sign arrives as `0xB0`).

## Selecting metrics

`metrics` takes names or kinds, case-insensitive. For each selector, exact matches on name or kind win; with none, substring matches are used. So `GPU temperature` picks only that source, while `temperature` picks every temperature. Substrings match broadly: `ram` also matches `Framerate`. Use the exact name (`RAM usage`) or the kind (`ram_usage`) to be precise. Blank selectors are rejected. When nothing matches, `afterburner_readings` returns a `note` listing the enabled metrics.

`afterburner_status` lists enabled metrics by name, with `(GPU n)` appended when Afterburner sees more than one GPU.

With `gpu`, readings of other GPUs are dropped; machine-wide readings stay. A `gpu` index Afterburner does not report adds a `gpu_note`.

## History

A background thread checks the mapping every 500 ms and records a poll when Afterburner's poll time changes. That time has one-second resolution, so at most one poll per second is kept, which matches Afterburner's default one-second polling period; faster polling is thinned to one per second. It keeps the last 10 minutes in memory. History starts when the server starts and is lost when it exits. Gaps appear while Afterburner is closed.

`afterburner_history` returns, per matching series (a name on one GPU or instance), its `name`, `kind`, `units`, `gpu` or `instance` as in readings, and:

- `points` as `[unix_seconds, value]` (seconds with millisecond precision, as the server recorded them);
- `min`, `max`, `avg` and `last` over the whole window before downsampling.

A window longer than `max_points` polls is averaged into `max_points` consecutive buckets whose sizes differ by at most one point. Unavailable values are left out, not recorded as zero.

## Freshness

Readings include `poll_time` and `poll_age_seconds`. Past 10 seconds a `warning` says the readings may be stale; Afterburner may be hung or its monitoring paused.

## Errors

Protocol errors (unknown method, unknown tool, malformed JSON) are JSON-RPC errors. Tool-level failures are tool results with `isError: true` and a message the model can act on: Afterburner not running, invalid layout, bad arguments. `afterburner_status` never fails because Afterburner is closed: it reports `available: false` with the reason.

## Security

- Read-only access to one named mapping; no writes, no other processes, no files.
- No network: stdio only. There is no endpoint to expose.
- Input from the mapping is untrusted and bounds-checked before use.
