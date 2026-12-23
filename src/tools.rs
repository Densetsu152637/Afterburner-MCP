//! The MCP tools: their schemas and handlers.

use crate::history::History;
use crate::layout::Snapshot;
use crate::layout::NO_GPU;
use crate::profile_tools::{self, ProfileAccess};
use crate::shm::ShmError;
use crate::source::{scope, Scope};
use crate::view::{entry_json, gpu_json, metric_label, round, Selector};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};

/// Seconds after which a poll counts as stale (Afterburner hung or paused).
pub const STALE_AFTER_S: i64 = 10;
const MAX_HISTORY_S: u64 = 600;
const DEFAULT_HISTORY_S: u64 = 60;
const DEFAULT_POINTS: u64 = 120;

/// What the tools work with: the mapping, the shared history, a clock, and the
/// installed Afterburner when the user allowed profiles.
pub struct Ctx {
    pub history: Arc<Mutex<History>>,
    pub read: fn() -> Result<Vec<u8>, ShmError>,
    pub now_ms: fn() -> u64,
    pub profiles: Option<ProfileAccess>,
}

/// A failed call, reported to the model as an `isError` result.
#[derive(Debug, PartialEq, Eq)]
pub struct ToolError(pub String);

impl From<ShmError> for ToolError {
    fn from(err: ShmError) -> Self {
        Self(err.to_string())
    }
}

/// Tool list for `tools/list`; the profile tools only when they are allowed.
#[must_use]
pub fn definitions(ctx: &Ctx) -> Value {
    let profile_tools = ctx.profiles.as_ref().map(|_| profile_tools::definitions());
    monitoring_definitions()
        .into_iter()
        .chain(profile_tools.into_iter().flatten())
        .collect()
}

fn monitoring_definitions() -> [Value; 3] {
    let read_only = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false,
    });
    [
        json!({
            "name": "afterburner_status",
            "title": "Afterburner status",
            "description": "Whether MSI Afterburner monitoring is readable, how fresh its last poll is, the GPUs it sees, which metrics are enabled on its Monitoring tab, and how much history this server holds.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": read_only,
        }),
        json!({
            "name": "afterburner_readings",
            "title": "Current hardware readings",
            "description": "Current MSI Afterburner readings: GPU temperature, usage, clocks, VRAM used, fan, power, voltage, framerate, and CPU, RAM and disk metrics when enabled. Only metrics enabled on Afterburner's Monitoring tab exist. A value of null means the sensor has no reading right now.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "metrics": {
                        "type": "array", "items": { "type": "string" },
                        "description": "Optional. Metric names or kinds (such as \"GPU temperature\", \"core_clock\", \"temperature\"); exact matches win, otherwise substrings. Omit for all."
                    },
                    "gpu": { "type": "integer", "minimum": 0, "description": "Optional. Only this GPU's metrics (machine-wide metrics are kept)." }
                },
                "additionalProperties": false
            },
            "annotations": read_only,
        }),
        json!({
            "name": "afterburner_history",
            "title": "Recent hardware history",
            "description": "Recent time series of chosen metrics, sampled from Afterburner's polls while this server runs (at most one point per second, up to the last 10 minutes), with min, max, average and last value.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "metrics": {
                        "type": "array", "items": { "type": "string" }, "minItems": 1,
                        "description": "Metric names or kinds, matched as in afterburner_readings."
                    },
                    "seconds": { "type": "integer", "minimum": 1, "maximum": MAX_HISTORY_S, "default": DEFAULT_HISTORY_S },
                    "max_points": { "type": "integer", "minimum": 1, "maximum": 600, "default": DEFAULT_POINTS, "description": "Points per series; longer series are averaged into buckets." }
                },
                "required": ["metrics"],
                "additionalProperties": false
            },
            "annotations": read_only,
        }),
    ]
}

/// Runs a tool. `None` when no tool has that name.
pub fn call(ctx: &Ctx, name: &str, args: &Map<String, Value>) -> Option<Result<Value, ToolError>> {
    let handler: fn(&Ctx, &Map<String, Value>) -> Result<Value, ToolError> = match name {
        "afterburner_status" => status,
        "afterburner_readings" => readings,
        "afterburner_history" => history,
        "afterburner_profiles" => {
            return ctx
                .profiles
                .as_ref()
                .map(|p| Ok(profile_tools::list(ctx, p)))
        }
        "afterburner_apply_profile" => {
            return ctx
                .profiles
                .as_ref()
                .map(|p| profile_tools::apply(ctx, p, args))
        }
        _ => return None,
    };
    Some(handler(ctx, args))
}

/// The current mapping, parsed.
pub fn snapshot(ctx: &Ctx) -> Result<Snapshot, ToolError> {
    Ok(crate::shm::snapshot(ctx.read)?)
}

/// Seconds since the last Afterburner poll.
pub fn poll_age_s(ctx: &Ctx, snap: &Snapshot) -> i64 {
    let now_s = i64::try_from((ctx.now_ms)() / 1000).unwrap_or(i64::MAX);
    now_s.saturating_sub(i64::from(snap.poll_time)).max(0)
}

fn freshness(ctx: &Ctx, snap: &Snapshot) -> Map<String, Value> {
    let age = poll_age_s(ctx, snap);
    let mut out = Map::new();
    out.insert("poll_time".into(), json!(snap.poll_time));
    out.insert("poll_age_seconds".into(), json!(age));
    if age > STALE_AFTER_S {
        out.insert(
            "warning".into(),
            json!(format!(
                "last Afterburner poll was {age} s ago; readings may be stale"
            )),
        );
    }
    out
}

fn status(ctx: &Ctx, _args: &Map<String, Value>) -> Result<Value, ToolError> {
    let (window_s, polls) = {
        let history = ctx.history.lock().unwrap_or_else(PoisonError::into_inner);
        (history.window_ms() / 1000, history.len())
    };
    let history = json!({ "window_seconds": window_s, "polls_held": polls });
    let snap = match snapshot(ctx) {
        Ok(snap) => snap,
        Err(ToolError(reason)) => {
            return Ok(json!({ "available": false, "reason": reason, "history": history }))
        }
    };
    let mut out = freshness(ctx, &snap);
    out.insert("available".into(), json!(true));
    out.insert(
        "version".into(),
        json!(format!("{}.{}", snap.version.0, snap.version.1)),
    );
    out.insert(
        "gpus".into(),
        snap.gpus
            .iter()
            .enumerate()
            .map(|(i, g)| gpu_json(i, g))
            .collect(),
    );
    out.insert(
        "metrics".into(),
        snap.entries
            .iter()
            .map(|e| json!(metric_label(e, snap.gpus.len() > 1)))
            .collect(),
    );
    out.insert("history".into(), history);
    Ok(Value::Object(out))
}

fn selectors(args: &Map<String, Value>) -> Result<Vec<Selector>, ToolError> {
    let Some(raw) = args.get("metrics") else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| ToolError("metrics must be an array of strings".into()))?;
    items
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|text| !text.trim().is_empty())
                .map(Selector::new)
                .ok_or_else(|| ToolError("metrics must be an array of non-empty strings".into()))
        })
        .collect()
}

fn bounded(args: &Map<String, Value>, key: &str, default: u64, max: u64) -> Result<u64, ToolError> {
    match args.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| ToolError(format!("{key} must be an integer from 1 to {max}"))),
    }
}

fn readings(ctx: &Ctx, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let chosen = selectors(args)?;
    let gpu = match args.get("gpu") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| ToolError("gpu must be a non-negative integer".into()))?,
        ),
    };
    let snap = snapshot(ctx)?;
    let picked = Selector::choose(
        &chosen,
        snap.entries.iter().map(|e| (e.name.as_str(), e.src_id)),
    );
    let rows: Vec<Value> = picked
        .into_iter()
        .map(|i| entry_json(&snap.entries[i]))
        .filter(|row| gpu.is_none_or(|g| row.get("gpu").is_none_or(|v| v.as_u64() == Some(g))))
        .collect();
    let mut out = freshness(ctx, &snap);
    if rows.is_empty() {
        let enabled: Vec<&str> = snap.entries.iter().map(|e| e.name.as_str()).collect();
        out.insert(
            "note".into(),
            json!(format!(
                "no enabled metric matched; enabled: {}",
                enabled.join(", ")
            )),
        );
    }
    if let Some(g) = gpu.filter(|&g| usize::try_from(g).map_or(true, |g| g >= snap.gpus.len())) {
        out.insert(
            "gpu_note".into(),
            json!(format!(
                "Afterburner reports {} GPU(s); there is no GPU {g}",
                snap.gpus.len()
            )),
        );
    }
    out.insert("readings".into(), Value::Array(rows));
    Ok(Value::Object(out))
}

/// Unix seconds with millisecond precision: several polls can share a second.
#[allow(clippy::cast_precision_loss)]
fn unix_seconds(at_ms: u64) -> f64 {
    at_ms as f64 / 1000.0
}

fn history(ctx: &Ctx, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let chosen = selectors(args)?;
    if chosen.is_empty() {
        return Err(ToolError("metrics needs at least one name or kind".into()));
    }
    let seconds = bounded(args, "seconds", DEFAULT_HISTORY_S, MAX_HISTORY_S)?;
    let max_points = bounded(args, "max_points", DEFAULT_POINTS, 600)?;
    let now = (ctx.now_ms)();
    let history = ctx.history.lock().unwrap_or_else(PoisonError::into_inner);
    let series: Vec<Value> = history
        .query(&chosen, now.saturating_sub(seconds * 1000), usize::try_from(max_points).unwrap_or(600))
        .into_iter()
        .map(|s| {
            let mut row = json!({
                "name": s.meta.name,
                "kind": crate::source::kind(s.meta.src_id),
                "units": s.meta.units,
                "min": round(s.min), "max": round(s.max), "avg": round(s.avg), "last": round(s.last),
                "points": s.points.iter().map(|&(at, v)| json!([unix_seconds(at), round(v)])).collect::<Vec<_>>(),
            });
            match (scope(s.meta.src_id, s.meta.index.unwrap_or(NO_GPU)), s.meta.index) {
                (Scope::Gpu, Some(i)) => row["gpu"] = json!(i),
                (Scope::Plugin, Some(i)) => row["instance"] = json!(i),
                _ => {}
            }
            row
        })
        .collect();
    let mut out =
        json!({ "seconds": seconds, "point_format": ["unix_seconds", "value"], "series": series });
    if history.len() == 0 {
        out["note"] = json!("no polls recorded yet: history starts when this server starts and Afterburner is running");
    }
    Ok(out)
}
