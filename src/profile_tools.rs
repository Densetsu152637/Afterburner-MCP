//! The profile tools, registered only with `--allow-profiles`: list the saved
//! slots, and ask Afterburner to load one of them.

use crate::consent::{self, NoPrompt};
use crate::launch::{self, InstallError, Launch, Outcome};
use crate::layout::{Gpu, Snapshot};
use crate::profile_file::{slot_state, Saved, Slot, SlotState};
use crate::requests::{Patience, Requests, Status};
use crate::tools::{poll_age_s, snapshot, Ctx, ToolError, STALE_AFTER_S};
use serde_json::{json, Map, Value};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Far above a real profile file (tens of kilobytes).
const MAX_FILE_BYTES: u64 = 1 << 20;

/// Short, because the protocol loop answers nothing else meanwhile.
const PATIENCE: Patience = Patience {
    answer: Duration::from_secs(3),
    exit: Duration::from_secs(1),
};

const WAITING: &str = "Waiting for approval on the PC's screen: Windows asks for administrator rights for MSI Afterburner, perhaps only as a flashing taskbar button. Nothing is loaded until the user accepts. Ask the user to answer it, then call afterburner_profiles and read last_request; calling afterburner_apply_profile again after the answer would be a new request.";
const STARTED: &str = "Windows allowed the start, and Afterburner was started with the request. That does not prove that the profile is active: the monitoring data does not hold the applied offsets. As a hint, compare clocks, power and fan speed in afterburner_readings under the same load; the user can see the settings in Afterburner's main window.";
const DECLINED: &str = "the administrator prompt was declined or closed without an answer, so no profile was loaded; do not ask again unless the user wants to";
const VALUES_NOTE: &str = "Offsets are the saved slider values. A slot can also hold a voltage/frequency curve, voltage and fan settings, which are not shown.";

/// How the profile tools reach the installed Afterburner.
pub struct ProfileAccess {
    pub installed_exe: fn() -> Result<PathBuf, InstallError>,
    /// `Ok` when Windows will ask the user before an elevated start.
    pub prompt_expected: fn() -> Result<(), NoPrompt>,
    pub read_file: fn(&Path) -> io::Result<Vec<u8>>,
    pub requests: Requests,
}

impl ProfileAccess {
    /// The real installation on this machine.
    #[must_use]
    pub fn system() -> Self {
        Self {
            installed_exe: launch::installed_exe,
            prompt_expected: consent::prompt_expected,
            read_file: read_bounded,
            requests: Requests::new(Arc::new(launch::start), Arc::new(Instant::now), PATIENCE),
        }
    }
}

impl From<InstallError> for ToolError {
    fn from(err: InstallError) -> Self {
        Self(err.to_string())
    }
}

impl From<NoPrompt> for ToolError {
    fn from(err: NoPrompt) -> Self {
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
            "description": "Which of Afterburner's profile slots 1 to 5 hold saved hardware settings, with the core and memory clock offsets and the power limit saved for each GPU. last_request says what became of the last afterburner_apply_profile call, even while Afterburner is closed. Changes nothing.",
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
            "description": "Changes the graphics card's settings: asks MSI Afterburner to load the profile the user saved in a slot, replacing the clocks, voltage, power limit and fan settings now in use. The user must approve a Windows administrator prompt at the PC each time, so call it only when the user asked for that profile, and tell them about the prompt first. Look at afterburner_profiles before. Refuses empty slots, refuses when Windows would not ask, and refuses new requests for at least a minute after one was declined. Returns after a few seconds, even if the prompt is still open. The result never proves that the card changed.",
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
                // Each call asks the user again.
                "idempotentHint": false,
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

fn read_card(access: &ProfileAccess, folder: &Path, id: &str) -> Result<Option<Vec<u8>>, String> {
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

fn cards<'a>(access: &ProfileAccess, exe: &Path, snap: &'a Snapshot) -> Vec<Card<'a>> {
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

/// What is known about a request; never claims that the profile is active.
fn request_json(request: &Status) -> Value {
    let (status, message) = match &request.outcome {
        None => ("waiting_for_user", WAITING.to_owned()),
        Some(Outcome::Running | Outcome::Exited(_)) => ("started", STARTED.to_owned()),
        Some(Outcome::Declined) => ("declined", DECLINED.to_owned()),
        Some(Outcome::Failed(reason)) => ("failed", failure(reason)),
    };
    let mut out = json!({
        "requested_slot": request.slot.number(),
        "status": status,
        "applied_confirmed": false,
        "message": message,
        "new_request_in_seconds": seconds(request.pause),
    });
    match &request.outcome {
        Some(Outcome::Running) => out["process"] = json!({ "state": "running" }),
        Some(Outcome::Exited(code)) => {
            out["process"] = json!({ "state": "exited", "exit_code": code });
        }
        _ => {}
    }
    out
}

/// Whole seconds, rounded up so that waiting them is enough.
fn seconds(pause: Duration) -> u64 {
    pause
        .as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(u64::MAX)
}

/// Why a new request must wait; `None` when it may go ahead.
fn paused(last: &Status) -> Option<String> {
    let left = seconds(last.pause);
    match &last.outcome {
        _ if left == 0 => None,
        None => None,
        Some(Outcome::Running | Outcome::Exited(_)) => Some(format!(
            "slot {} was requested a moment ago; wait {left} s",
            last.slot.number()
        )),
        Some(Outcome::Declined | Outcome::Failed(_)) => Some(format!(
            "the last request was declined or failed, so no new one is accepted for {left} s, for any slot; do not retry by yourself, ask the user first"
        )),
    }
}

fn failure(reason: &str) -> String {
    format!("Windows could not start MSI Afterburner, so no profile was loaded: {reason}")
}

/// Handler of `afterburner_profiles`. The last request is reported even when the
/// slots can't be: Afterburner may close while the prompt is open.
pub fn list(ctx: &Ctx, access: &ProfileAccess) -> Value {
    let last_request = access.requests.newest().as_ref().map(request_json);
    match slots(ctx, access) {
        Ok(slots) => json!({
            "available": true, "slots": slots, "last_request": last_request, "note": VALUES_NOTE,
        }),
        Err(ToolError(reason)) => json!({
            "available": false, "reason": reason, "last_request": last_request,
        }),
    }
}

fn slots(ctx: &Ctx, access: &ProfileAccess) -> Result<Vec<Value>, ToolError> {
    let snap = running(ctx)?;
    let cards = cards(access, &(access.installed_exe)()?, &snap);
    Ok(Slot::all()
        .map(|slot| {
            let gpus: Vec<Value> = cards
                .iter()
                .map(|card| state_json(card, &card.slot(slot)))
                .collect();
            json!({ "slot": slot.number(), "gpus": gpus })
        })
        .collect())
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
    access: &ProfileAccess,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let slot = slot_argument(args)?;
    let number = slot.number();
    if let Some(last) = access.requests.newest() {
        // One prompt at a time: repeating the call reports on the open one.
        if last.outcome.is_none() {
            if last.slot == slot {
                return Ok(request_json(&last));
            }
            return Err(ToolError(format!(
                "slot {number} was not requested: the administrator prompt for slot {} is still open on the PC's screen; the user must answer it first",
                last.slot.number()
            )));
        }
        if let Some(reason) = paused(&last) {
            return Err(ToolError(format!(
                "slot {number} was not requested: {reason}"
            )));
        }
    }
    (access.prompt_expected)()?;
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
    let request = access
        .requests
        .begin(slot, Launch::profile(&exe, slot))
        .map_err(|err| ToolError(failure(&err.to_string())))?;
    let refusal = match &request.outcome {
        Some(Outcome::Declined) => Some(DECLINED.to_owned()),
        Some(Outcome::Failed(reason)) => Some(failure(reason)),
        _ => None,
    };
    if let Some(refusal) = refusal {
        return Err(ToolError(format!(
            "{refusal}. No new request is accepted for {} s",
            seconds(request.pause)
        )));
    }
    let mut out = request_json(&request);
    out["saved_settings"] = json!(gpus);
    out["note"] = json!(VALUES_NOTE);
    Ok(out)
}
