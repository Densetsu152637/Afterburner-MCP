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

## Profiles

The profile tools exist only when the server is started with `--allow-profiles`. Without it they are not listed, and calling them is an unknown-tool error. Any other argument stops the server with exit code 2 and a usage line on stderr.

### Which slots are saved

Afterburner keeps one file per card, `Profiles\<GPU ID>.cfg` in its install folder, where the ID is the one it publishes in shared memory. Each slot is a `[ProfileN]` section. The server reads that file on every call and never writes it. For each GPU a slot is:

- `empty`: the card has no file, the slot has no section, or its keys have no values (that is how Afterburner leaves a cleared slot). A slot that stores only monitoring settings also shows as empty here;
- `saved`: with `core_clock_offset_mhz` and `memory_clock_offset_mhz` (the file's `CoreClkBoost` and `MemClkBoost`, in kHz there) and `power_limit_percent`; `null` when the card's profile has no such value;
- `unreadable`, with a `reason`: the file cannot be opened or is not a profile file, a value is not a number, or the profile `Format` is not 2.

A slot can also hold a voltage/frequency curve, voltage and fan settings, and monitoring settings. These are not shown, so with a custom curve the core offset does not tell the whole story.

### Loading a slot

`afterburner_apply_profile` takes `slot`, an integer from 1 to 5, and nothing else. In order, it:

1. checks that Afterburner is running: its mapping is readable and its last poll is at most 10 seconds old. Monitoring must be on, with a polling period under 10 seconds;
2. takes Afterburner's path from `InstallPath` in the machine-wide registry key its installer writes, `HKLM\SOFTWARE\WOW6432Node\MSI\Afterburner`. It must be a plain path to an existing `MSIAfterburner.exe` on a local disk: no network or device path and no `..`. The file's signature is not checked. A copy without that key is not supported;
3. checks the slot on every GPU Afterburner reports;
4. opens `MSIAfterburner.exe` with the argument `-ProfileN` through Windows' `ShellExecuteEx`, with the verb `runas`, which asks for administrator rights. No command shell is involved.

Before step 1 it checks for an open prompt or a pause from an earlier call, and that Windows will ask the user (see below).

**No silent loads.** The server refuses when Windows would start Afterburner without asking: when the server itself has administrator rights, when User Account Control is off (`EnableLUA` is 0), or when the policy elevates administrators without prompting (`ConsentPromptBehaviorAdmin` is 0). It also refuses, with the reason, when one of these cannot be read or has an unknown value.

**The administrator prompt.** Afterburner needs administrator rights, and the server asks for them in the start itself. It does not rely on Afterburner's manifest, because a compatibility setting (`RunAsInvoker`) can switch that request off. So Windows shows its prompt on the PC's screen, sometimes only as a flashing taskbar button. The server never answers, hides or avoids it. The call waits up to 3 seconds for the answer, plus 1 second for the started process to end; other calls are answered after that, even while the prompt stays open. `status` is then:

- `waiting_for_user`: the prompt is still open. Read `last_request` in `afterburner_profiles` later to see the answer;
- `started`: Windows allowed the start. `process` is `running`, or `exited` with its exit code. The server watches the process for 10 seconds and never stops it;
- `declined` or `failed`: nothing was loaded. In the call itself these are errors. Windows also reports a prompt that timed out as declined.

Only one prompt of this server is open at a time. While it is, a call for the same slot returns `waiting_for_user` again, and a call for another slot is an error. A second server process, started by another client, does not know about the first one's prompt or pauses.

**Pauses.** After a declined, timed-out or failed request, no new one is accepted for any slot for 60 seconds. The pause doubles with each such request in a row, up to 15 minutes; a successful start, or an hour without a request, resets it. After a successful start the pause is 5 seconds. The refusal and `new_request_in_seconds` in `last_request` say how long is left. The pauses are kept in memory, so restarting the server ends them.

**Afterburner or the client closes.** `afterburner_profiles` still returns `last_request` when the slots cannot be listed; it then has `available: false` and a `reason`. If Afterburner is closed while the prompt is open, accepting it starts Afterburner anew. What happens to an open prompt when the MCP client closes has not been tested: the server ends, and the prompt may stay and may still start Afterburner when accepted.

**Several GPUs.** Afterburner's help says that it saves slots for all GPUs together, and that its tray menu and hotkeys apply a profile to all of them. It does not say this for the command line. The server can't choose a GPU. It refuses when the slot is unreadable on any GPU or empty on all of them. When only some GPUs have it saved, it goes on, and `saved_settings` shows which.

**What the result means.** `applied_confirmed` is always `false`: the monitoring mapping does not hold the applied offsets, and clocks change with load, so no reading proves that a profile is active. Comparing `afterburner_readings` before and after under the same load is a hint; Afterburner's main window shows the settings.

Afterburner's documentation mentions command line based profile activation but not the `-ProfileN` option itself. It was tried by hand on a PC with one GPU: started from a program without administrator rights, it showed the prompt, and after approval the running Afterburner changed its profile within seconds and the new process ended. The same start through this server has not been tried on a real card yet.

## Errors

Protocol errors (unknown method, unknown tool, malformed JSON) are JSON-RPC errors. Tool-level failures are tool results with `isError: true` and a message the model can act on: Afterburner not running, invalid layout, bad arguments, a profile slot that is empty or cannot be read, an administrator prompt that was declined, or a request that Windows would not ask about or that comes too soon. `afterburner_status` never fails because Afterburner is closed: it reports `available: false` with the reason.

## Security

- By default: read-only access to one named mapping; no writes, no other processes, no files.
- With `--allow-profiles`: also reads one registry value and Afterburner's profile files, and can ask Windows to start Afterburner's own executable with one fixed argument, `-Profile1` to `-Profile5`, which the user approves in Windows' prompt; it also reads two User Account Control policy values. The client chooses only the slot number, never a path or an argument. GPU IDs from the mapping are checked before they are used as file names.
- MCP annotations: `afterburner_apply_profile` is marked not read-only, destructive (it replaces the settings in use) and not idempotent (each call asks the user again). Clients may use these to ask you first; they are hints, not a guard.
- Windows finds out how to open a program through file-type settings that each user can override. The server does not guard against software that has already changed how `.exe` files open in the user's account: Windows could then start another program, with or without a prompt. Read the program name in the prompt before you accept.
- No network: stdio only. There is no endpoint to expose.
- Input from the mapping is untrusted and bounds-checked before use.
