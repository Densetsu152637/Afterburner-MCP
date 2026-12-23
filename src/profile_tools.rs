//! The profile tools, registered only with `--allow-profiles`: list the saved
//! slots, and ask Afterburner to load one of them.

use crate::launch::{self, LaunchError, Started};
use crate::layout::{Gpu, Snapshot};
use crate::profile_file::{slot_state, Saved, Slot, SlotState};
use crate::tools::{poll_age_s, snapshot, Ctx, ToolError, STALE_AFTER_S};
use serde_json::{json, Map, Value};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Far above a real profile file (tens of kilobytes).
const MAX_FILE_BYTES: u64 = 1 << 20;

const NOT_CONFIRMED: &str = "The request was handed to Afterburner. This server cannot confirm that the profile is active: Afterburner's monitoring data does not hold the applied offsets, and clocks change with load. The user can check Afterburner's main window.";
const VALUES_NOTE: &str = "Offsets are the saved slider values. A slot can also hold a voltage/frequency curve, voltage and fan settings, which are not shown.";

/// How the profile tools reach the installed Afterburner.
#[derive(Clone, Copy)]
pub struct ProfileAccess {
    pub installed_exe: fn() -> Result<PathBuf, LaunchError>,
    pub read_file: fn(&Path) -> io::Result<Vec<u8>>,
    pub start: fn(Command) -> Result<Started, LaunchError>,
}

impl ProfileAccess {
    /// The real installation on this machine.
    pub const SYSTEM: Self = Self {
        installed_exe: launch::installed_exe,
        read_file: read_bounded,
        start: launch::start,
    };
}

impl From<LaunchError> for ToolError {
    fn from(err: LaunchError) -> Self {
        Self(err.to_string())
    }
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let read = File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if read as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file is too large",
        ));
    }
    Ok(bytes)
}

/// Definitions for `tools/list`.
#[must_use]
pub fn definitions() -> [Value; 2] {
    [
        json!({
            "name": "afterburner_profiles",
            "title": "Saved Afterburner profiles",
            "description": "Which of Afterburner's profile slots 1 to 5 hold saved hardware settings, with the core and memory clock offsets and the power limit saved for each GPU. Changes nothing.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "afterburner_apply_profile",
            "title": "Load a saved Afterburner profile",
            "description": "Changes the graphics card's settings: asks MSI Afterburner to load the profile the user saved in a slot, replacing the clocks, voltage, power limit and fan settings now in use. Call it only when the user asked for that profile; look at afterburner_profiles first. Refuses empty slots. The result says whether the request was sent, not that the card changed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot": { "type": "integer", "minimum": 1, "maximum": Slot::COUNT, "description": "The profile slot to load." }
                },
                "required": ["slot"],
                "additionalProperties": false
            },
            // Destructive in MCP's sense: it replaces the current settings, it does not only add.
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
    ]
}

/// One GPU Afterburner reports, with its profile file or why it can't be read.
struct Card<'a> {
    index: usize,
    gpu: &'a Gpu,
    /// `None` when Afterburner has no profile file for the card.
    file: Result<Option<Vec<u8>>, String>,
}

impl Card<'_> {
    fn slot(&self, slot: Slot) -> Result<SlotState, String> {
        match &self.file {
            Err(reason) => Err(reason.clone()),
            Ok(None) => Ok(SlotState::Empty),
            Ok(Some(bytes)) => slot_state(bytes, slot).map_err(|err| err.to_string()),
        }
    }
}

/// The card's profile file name. The ID comes from shared memory, so anything
/// that could leave the Profiles folder is refused.
fn file_name(id: &str) -> Option<String> {
    let plain = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'&');
    (id.starts_with("VEN_") && plain).then(|| format!("{id}.cfg"))
}

fn read_card(access: ProfileAccess, folder: &Path, id: &str) -> Result<Option<Vec<u8>>, String> {
    let name =
        file_name(id).ok_or_else(|| "Afterburner gives no usable ID for this GPU".to_owned())?;
    match (access.read_file)(&folder.join(name)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("its profile file could not be read: {err}")),
    }
}

/// The GPUs of a running Afterburner. A mapping can outlive a killed Afterburner,
/// and starting it then would launch a new instance, so old polls are refused.
fn running(ctx: &Ctx) -> Result<Snapshot, ToolError> {
    let snap = snapshot(ctx)?;
    let age = poll_age_s(ctx, &snap);
    if age > STALE_AFTER_S {
        return Err(ToolError(format!(
            "MSI Afterburner does not seem to be running: its last poll was {age} s ago"
        )));
    }
    if snap.gpus.is_empty() {
        return Err(ToolError("Afterburner reports no GPU".into()));
    }
    Ok(snap)
}

fn cards<'a>(access: ProfileAccess, exe: &Path, snap: &'a Snapshot) -> Vec<Card<'a>> {
    let folder = exe.with_file_name("Profiles");
    snap.gpus
        .iter()
        .enumerate()
        .map(|(index, gpu)| Card {
            index,
            gpu,
            file: read_card(access, &folder, &gpu.id),
        })
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn mhz(khz: i64) -> f64 {
    khz as f64 / 1000.0
}

fn state_json(card: &Card, state: &Result<SlotState, String>) -> Value {
    let mut out = json!({ "gpu": card.index, "device": card.gpu.device });
    match state {
        Ok(SlotState::Empty) => out["state"] = json!("empty"),
        Err(reason) => {
            out["state"] = json!("unreadable");
            out["reason"] = json!(reason);
        }
        Ok(SlotState::Saved(Saved {
            core_offset_khz,
            memory_offset_khz,
            power_limit_percent,
        })) => {
            out["state"] = json!("saved");
            out["core_clock_offset_mhz"] = json!(core_offset_khz.map(mhz));
            out["memory_clock_offset_mhz"] = json!(memory_offset_khz.map(mhz));
            out["power_limit_percent"] = json!(power_limit_percent);
        }
    }
    out
}

/// Handler of `afterburner_profiles`.
pub fn list(ctx: &Ctx, access: ProfileAccess) -> Result<Value, ToolError> {
    let snap = running(ctx)?;
    let cards = cards(access, &(access.installed_exe)()?, &snap);
    let slots: Vec<Value> = Slot::all()
        .map(|slot| {
            let gpus: Vec<Value> = cards
                .iter()
                .map(|card| state_json(card, &card.slot(slot)))
                .collect();
            json!({ "slot": slot.number(), "gpus": gpus })
        })
        .collect();
    Ok(json!({ "slots": slots, "note": VALUES_NOTE }))
}

fn slot_argument(args: &Map<String, Value>) -> Result<Slot, ToolError> {
    if let Some(extra) = args.keys().find(|key| *key != "slot") {
        return Err(ToolError(format!(
            "unknown argument {extra}; slot is the only one"
        )));
    }
    args.get("slot")
        .and_then(Value::as_u64)
        .and_then(Slot::new)
        .ok_or_else(|| ToolError(format!("slot must be an integer from 1 to {}", Slot::COUNT)))
}

/// Handler of `afterburner_apply_profile`. Everything is checked before
/// Afterburner is started.
pub fn apply(
    ctx: &Ctx,
    access: ProfileAccess,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let slot = slot_argument(args)?;
    let number = slot.number();
    let snap = running(ctx)?;
    let exe = (access.installed_exe)()?;
    let cards = cards(access, &exe, &snap);
    let states: Vec<_> = cards.iter().map(|card| card.slot(slot)).collect();
    if let Some((card, reason)) = cards
        .iter()
        .zip(&states)
        .find_map(|(card, state)| state.as_ref().err().map(|reason| (card, reason)))
    {
        return Err(ToolError(format!(
            "slot {number} cannot be checked for GPU {}: {reason}; nothing was loaded",
            card.index
        )));
    }
    if states.iter().all(|state| state == &Ok(SlotState::Empty)) {
        return Err(ToolError(format!(
            "profile slot {number} is empty: it holds no saved hardware settings, so nothing was loaded; save a profile to it in Afterburner first"
        )));
    }
    let gpus: Vec<Value> = cards
        .iter()
        .zip(&states)
        .map(|(card, state)| state_json(card, state))
        .collect();
    let started = (access.start)(launch::command(&exe, slot))?;
    let process = match started {
        Started::Exited(code) => json!({ "state": "exited", "exit_code": code }),
        Started::StillRunning => json!({ "state": "still_running" }),
    };
    Ok(json!({
        "requested_slot": number,
        "request_sent": true,
        "applied_confirmed": false,
        "confirmation": NOT_CONFIRMED,
        "process": process,
        "saved_settings": gpus,
        "note": VALUES_NOTE,
    }))
}
