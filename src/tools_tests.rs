//! Behaviour of the tools and the protocol loop, against fixture buffers.

use crate::history::History;
use crate::layout::{fixture::build, parse, NO_GPU};
use crate::rpc::handle;
use crate::shm::ShmError;
use crate::tools::Ctx;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const NOW_MS: u64 = 1_700_000_005_000;

fn live() -> Result<Vec<u8>, ShmError> {
    Ok(build(
        &[
            (b"GPU temperature", b"\xB0C", 40.0, 0, 0x00),
            (b"GPU temperature", b"\xB0C", 55.0, 1, 0x00),
            (b"Core clock", b"MHz", 2805.0, 0, 0x20),
            (b"RAM usage", b"MB", 18063.0, 0, 0x91),
            (b"Framerate", b"FPS", f32::MAX, NO_GPU, 0x50),
        ],
        &["GPU A", "GPU B"],
        1_700_000_004,
    ))
}

fn stale() -> Result<Vec<u8>, ShmError> {
    Ok(build(
        &[(b"GPU usage", b"%", 3.0, 0, 0x30)],
        &[],
        1_699_999_000,
    ))
}

fn closed() -> Result<Vec<u8>, ShmError> {
    Err(ShmError::NotRunning)
}

fn ctx(read: fn() -> Result<Vec<u8>, ShmError>) -> Ctx {
    Ctx {
        history: Arc::new(Mutex::new(History::new(600_000))),
        read,
        now_ms: || NOW_MS,
        profiles: None,
    }
}

fn request(ctx: &Ctx, method: &str, params: &Value) -> Value {
    let line = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string();
    serde_json::from_str(&handle(ctx, &line).expect("a reply")).expect("json reply")
}

fn call(ctx: &Ctx, name: &str, args: &Value) -> Value {
    request(
        ctx,
        "tools/call",
        &json!({ "name": name, "arguments": args }),
    )["result"]
        .clone()
}

#[test]
fn initialize_negotiates_version_and_lists_three_read_only_tools() {
    let c = ctx(live);
    let init = request(
        &c,
        "initialize",
        &json!({ "protocolVersion": "2025-03-26" }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    let unknown = request(
        &c,
        "initialize",
        &json!({ "protocolVersion": "1999-01-01" }),
    );
    assert_eq!(unknown["result"]["protocolVersion"], "2025-06-18");
    let tools = request(&c, "tools/list", &json!({}))["result"]["tools"].clone();
    let names: Vec<&str> = tools
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "afterburner_status",
            "afterburner_readings",
            "afterburner_history"
        ]
    );
    assert!(tools
        .as_array()
        .expect("array")
        .iter()
        .all(|t| t["annotations"]
            == json!({
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            })));
}

#[test]
fn notifications_get_no_reply_and_bad_input_gets_errors() {
    let c = ctx(live);
    assert_eq!(
        handle(
            &c,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        ),
        None
    );
    assert_eq!(handle(&c, ""), None);
    let parse: Value = serde_json::from_str(&handle(&c, "{nope").expect("reply")).expect("json");
    assert_eq!(parse["error"]["code"], -32700);
    assert_eq!(
        request(&c, "resources/list", &json!({}))["error"]["code"],
        -32601
    );
    let unknown = request(&c, "tools/call", &json!({ "name": "format_disk" }));
    assert_eq!(unknown["error"]["code"], -32602);
}

#[test]
fn readings_filter_by_metric_and_gpu() {
    let c = ctx(live);
    let all = call(&c, "afterburner_readings", &json!({}));
    assert_eq!(all["isError"], false);
    let rows = all["structuredContent"]["readings"]
        .as_array()
        .expect("rows")
        .clone();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["units"], "\u{B0}C");
    assert_eq!(rows[4]["value"], Value::Null, "unavailable framerate");
    let gpu1 = call(
        &c,
        "afterburner_readings",
        &json!({ "metrics": ["temperature", "RAM usage"], "gpu": 1 }),
    );
    let rows = gpu1["structuredContent"]["readings"]
        .as_array()
        .expect("rows")
        .clone();
    assert_eq!(rows.len(), 2, "GPU 1's temperature plus machine-wide RAM");
    assert_eq!(
        (rows[0]["gpu"].clone(), rows[0]["value"].clone()),
        (json!(1), json!(55.0))
    );
    assert!(rows[1].get("gpu").is_none());
    let none = call(
        &c,
        "afterburner_readings",
        &json!({ "metrics": ["memory clock"] }),
    );
    let note = none["structuredContent"]["note"].as_str().expect("note");
    assert!(note.contains("Core clock"), "lists what is enabled: {note}");
}

#[test]
fn readings_reject_bad_arguments_as_tool_errors() {
    let c = ctx(live);
    let bad = call(&c, "afterburner_readings", &json!({ "metrics": "gpu" }));
    assert_eq!(bad["isError"], true);
    let blank = call(&c, "afterburner_history", &json!({ "metrics": [" "] }));
    assert_eq!(
        blank["isError"], true,
        "a blank selector would match everything"
    );
    let ghost = call(&c, "afterburner_readings", &json!({ "gpu": 5 }));
    assert!(ghost["structuredContent"]["gpu_note"].is_string());
    assert_eq!(
        call(&c, "afterburner_history", &json!({ "metrics": [] }))["isError"],
        true
    );
    let big = call(
        &c,
        "afterburner_history",
        &json!({ "metrics": ["gpu"], "seconds": 601 }),
    );
    assert_eq!(big["isError"], true);
}

#[test]
fn closed_afterburner_is_reported_not_crashed() {
    let c = ctx(closed);
    let status = call(&c, "afterburner_status", &json!({}));
    assert_eq!(status["structuredContent"]["available"], false);
    assert!(status["structuredContent"]["reason"]
        .as_str()
        .expect("reason")
        .contains("not running"));
    let readings = call(&c, "afterburner_readings", &json!({}));
    assert_eq!(readings["isError"], true);
}

#[test]
fn status_lists_gpus_metrics_and_flags_stale_polls() {
    let status = call(&ctx(live), "afterburner_status", &json!({}))["structuredContent"].clone();
    assert_eq!(status["available"], true);
    assert_eq!(status["poll_age_seconds"], 1);
    assert_eq!(status["gpus"][1]["device"], "GPU B");
    assert_eq!(status["metrics"][1], "GPU temperature (GPU 1)");
    assert_eq!(status["metrics"][3], "RAM usage");
    assert!(status.get("warning").is_none());
    let old = call(&ctx(stale), "afterburner_status", &json!({}))["structuredContent"].clone();
    assert!(old["warning"].as_str().expect("warning").contains("stale"));
}

#[test]
fn history_returns_recorded_series_in_window() {
    let c = ctx(live);
    {
        let mut h = c.history.lock().expect("lock");
        let snap = parse(&live().expect("fixture")).expect("parse");
        h.record(&snap, NOW_MS - 120_000);
        let mut later = snap;
        later.poll_time += 1;
        later.entries[0].value = Some(44.0);
        h.record(&later, NOW_MS - 1_000);
    }
    let out = call(
        &c,
        "afterburner_history",
        &json!({ "metrics": ["GPU temperature"], "seconds": 60 }),
    );
    let series = out["structuredContent"]["series"]
        .as_array()
        .expect("series")
        .clone();
    assert_eq!(series.len(), 2, "one series per GPU");
    assert_eq!(series[0]["gpu"], 0);
    assert_eq!(series[1]["gpu"], 1);
    assert_eq!(
        series[0]["points"],
        json!([[1_700_000_004.0, 44.0]]),
        "unix seconds with millisecond precision"
    );
    let wide = call(
        &c,
        "afterburner_history",
        &json!({ "metrics": ["GPU temperature"], "seconds": 600 }),
    );
    assert_eq!(wide["structuredContent"]["series"][0]["min"], 40.0);
    let empty = call(
        &ctx(live),
        "afterburner_history",
        &json!({ "metrics": ["gpu"] }),
    );
    assert!(empty["structuredContent"]["note"].is_string());
}
