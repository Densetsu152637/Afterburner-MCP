//! Behaviour of the profile tools through the protocol, with a made-up
//! installation. Nothing here can start a program.

use crate::history::History;
use crate::launch::{LaunchError, Started};
use crate::layout::fixture::build;
use crate::profile_file::fixture::{CARD, EMPTY_CARD};
use crate::profile_tools::ProfileAccess;
use crate::rpc::handle;
use crate::shm::ShmError;
use crate::tools::Ctx;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const NOW_S: u32 = 1_700_000_000;
const CARD_ID: &str = "VEN_1111&DEV_0001&SUBSYS_00000001&REV_00&BUS_1&DEV_0&FN_0";
const EMPTY_ID: &str = "VEN_1111&DEV_0002&SUBSYS_00000002&REV_00&BUS_2&DEV_0&FN_0";
const NO_FILE_ID: &str = "VEN_1111&DEV_0003&SUBSYS_00000003&REV_00&BUS_3&DEV_0&FN_0";
const DENIED_ID: &str = "VEN_1111&DEV_0004&SUBSYS_00000004&REV_00&BUS_4&DEV_0&FN_0";

thread_local! {
    /// Program and arguments of each start this test's thread asked for.
    static STARTS: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
}

/// A mapping whose GPUs have these IDs, last polled at `poll_time`.
fn mapping(ids: &[&str], poll_time: u32) -> Vec<u8> {
    let mut buf = build(&[], &vec!["GPU"; ids.len()], poll_time);
    let gpu_len = (buf.len() - 32) / ids.len().max(1);
    for (i, id) in ids.iter().enumerate() {
        let at = 32 + i * gpu_len;
        buf[at..at + id.len()].copy_from_slice(id.as_bytes());
    }
    buf
}

type Read = fn() -> Result<Vec<u8>, ShmError>;

const ONE_CARD: Read = || Ok(mapping(&[CARD_ID], NOW_S));

fn install_folder() -> PathBuf {
    std::env::temp_dir().join("made-up-afterburner")
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    assert_eq!(
        path.parent(),
        Some(install_folder().join("Profiles").as_path())
    );
    let is = |id: &str| path.file_name() == Some(format!("{id}.cfg").as_ref());
    if is(CARD_ID) {
        Ok(CARD.into())
    } else if is(EMPTY_ID) {
        Ok(EMPTY_CARD.into())
    } else if is(DENIED_ID) {
        Err(io::ErrorKind::PermissionDenied.into())
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}

#[allow(clippy::needless_pass_by_value)] // Same signature as launch::start.
fn record_start(command: Command) -> Result<Started, LaunchError> {
    let words = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| word.to_string_lossy().into_owned())
        .collect();
    STARTS.with_borrow_mut(|starts| starts.push(words));
    Ok(Started::Exited(Some(0)))
}

const ACCESS: ProfileAccess = ProfileAccess {
    installed_exe: || Ok(install_folder().join("MSIAfterburner.exe")),
    read_file,
    start: record_start,
};

fn ctx(read: Read, profiles: Option<ProfileAccess>) -> Ctx {
    Ctx {
        history: Arc::new(Mutex::new(History::new(600_000))),
        read,
        now_ms: || u64::from(NOW_S) * 1000,
        profiles,
    }
}

fn request(ctx: &Ctx, method: &str, params: &Value) -> Value {
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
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

fn apply(read: Read, args: &Value) -> Value {
    call(&ctx(read, Some(ACCESS)), "afterburner_apply_profile", args)
}

/// Asserts that the call failed without starting anything; returns its message.
fn refusal(result: &Value) -> String {
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(STARTS.take(), Vec::<Vec<String>>::new(), "nothing started");
    result["content"][0]["text"]
        .as_str()
        .expect("message")
        .to_owned()
}

#[test]
fn profile_tools_exist_only_when_allowed() {
    let tools = |c: &Ctx| request(c, "tools/list", &json!({}))["result"]["tools"].clone();
    let closed = ctx(ONE_CARD, None);
    assert_eq!(tools(&closed).as_array().map(Vec::len), Some(3));
    for name in ["afterburner_profiles", "afterburner_apply_profile"] {
        let reply = request(
            &closed,
            "tools/call",
            &json!({ "name": name, "arguments": { "slot": 1 } }),
        );
        assert_eq!(reply["error"]["code"], -32602, "{name} is unknown");
    }
    assert!(STARTS.take().is_empty());

    let open = tools(&ctx(ONE_CARD, Some(ACCESS)));
    assert_eq!(open.as_array().map(Vec::len), Some(5));
    assert_eq!(open[3]["annotations"]["readOnlyHint"], true);
    assert_eq!(open[4]["name"], "afterburner_apply_profile");
    assert_eq!(
        open[4]["annotations"],
        json!({
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": true,
            "openWorldHint": false,
        })
    );
    let properties = open[4]["inputSchema"]["properties"]
        .as_object()
        .expect("properties");
    assert_eq!(properties.keys().collect::<Vec<_>>(), ["slot"]);
}

#[test]
fn applying_a_saved_slot_starts_afterburner_once_and_claims_no_success() {
    let result = apply(ONE_CARD, &json!({ "slot": 1 }));
    assert_eq!(result["isError"], false, "{result}");
    let exe = install_folder().join("MSIAfterburner.exe");
    assert_eq!(
        STARTS.take(),
        [[exe.to_string_lossy().into_owned(), "-Profile1".to_owned()]]
    );
    let out = &result["structuredContent"];
    assert_eq!(out["requested_slot"], 1);
    assert_eq!(out["applied_confirmed"], false);
    assert_eq!(out["process"], json!({ "state": "exited", "exit_code": 0 }));
    assert_eq!(out["saved_settings"][0]["power_limit_percent"], 90);
}

#[test]
fn only_a_slot_number_is_accepted() {
    for args in [
        json!({}),
        json!({ "slot": 0 }),
        json!({ "slot": 6 }),
        json!({ "slot": -1 }),
        json!({ "slot": 1.5 }),
        json!({ "slot": "1" }),
        json!({ "slot": "1 -Profile2" }),
        json!({ "slot": 1, "core_clock": 100 }),
    ] {
        assert!(
            refusal(&apply(ONE_CARD, &args)).contains("slot"),
            "refused: {args}"
        );
    }
}

#[test]
fn empty_and_unreadable_slots_are_refused() {
    for slot in [2, 3] {
        assert!(refusal(&apply(ONE_CARD, &json!({ "slot": slot }))).contains("is empty"));
    }
    for slot in [4, 5] {
        assert!(refusal(&apply(ONE_CARD, &json!({ "slot": slot }))).contains("cannot be checked"));
    }
    let no_file = || Ok(mapping(&[NO_FILE_ID], NOW_S));
    assert!(refusal(&apply(no_file, &json!({ "slot": 1 }))).contains("is empty"));
    let denied = || Ok(mapping(&[DENIED_ID], NOW_S));
    assert!(refusal(&apply(denied, &json!({ "slot": 1 }))).contains("could not be read"));
}

#[test]
fn a_gpu_id_cannot_name_a_file_elsewhere() {
    for read in [
        (|| Ok(mapping(&["VEN_1/../../secret"], NOW_S))) as Read,
        || Ok(mapping(&[r"VEN_1\..\..\secret"], NOW_S)),
        || Ok(mapping(&["VEN_1:stream"], NOW_S)),
        || Ok(mapping(&[""], NOW_S)),
    ] {
        assert!(refusal(&apply(read, &json!({ "slot": 1 }))).contains("no usable ID"));
    }
}

#[test]
fn afterburner_must_be_running() {
    let closed = || Err(ShmError::NotRunning);
    assert!(refusal(&apply(closed, &json!({ "slot": 1 }))).contains("not running"));
    let left_over = || Ok(mapping(&[CARD_ID], NOW_S - 60));
    assert!(refusal(&apply(left_over, &json!({ "slot": 1 }))).contains("60 s ago"));
    let no_gpu = || Ok(mapping(&[], NOW_S));
    assert!(refusal(&apply(no_gpu, &json!({ "slot": 1 }))).contains("no GPU"));
}

#[test]
fn one_saved_card_is_enough_but_an_unreadable_one_stops_the_call() {
    let mixed = || Ok(mapping(&[EMPTY_ID, CARD_ID], NOW_S));
    let result = apply(mixed, &json!({ "slot": 1 }));
    assert_eq!(STARTS.take().len(), 1, "one start for all cards");
    let saved = &result["structuredContent"]["saved_settings"];
    assert_eq!(saved[0]["state"], "empty");
    assert_eq!(saved[1]["state"], "saved");

    let denied = || Ok(mapping(&[CARD_ID, DENIED_ID], NOW_S));
    assert!(refusal(&apply(denied, &json!({ "slot": 1 }))).contains("GPU 1"));
}

#[test]
fn missing_elevation_is_an_error_that_says_what_to_do() {
    let access = ProfileAccess {
        start: |_| Err(LaunchError::NeedsElevation),
        ..ACCESS
    };
    let result = call(
        &ctx(ONE_CARD, Some(access)),
        "afterburner_apply_profile",
        &json!({ "slot": 1 }),
    );
    let message = refusal(&result);
    assert!(message.contains("administrator rights"), "{message}");
    assert!(message.contains("Afterburner itself"), "{message}");
}

#[test]
fn listing_shows_every_slot_and_starts_nothing() {
    let result = call(
        &ctx(ONE_CARD, Some(ACCESS)),
        "afterburner_profiles",
        &json!({}),
    );
    assert!(STARTS.take().is_empty());
    let slots = &result["structuredContent"]["slots"];
    assert_eq!(slots.as_array().map(Vec::len), Some(5));
    assert_eq!(
        slots[0],
        json!({ "slot": 1, "gpus": [{
            "gpu": 0, "device": "GPU", "state": "saved",
            "core_clock_offset_mhz": -50.0,
            "memory_clock_offset_mhz": 12.5,
            "power_limit_percent": 90,
        }] })
    );
    assert_eq!(slots[1]["gpus"][0]["state"], "empty");
    assert_eq!(slots[3]["gpus"][0]["state"], "unreadable");
    assert!(slots[3]["gpus"][0]["reason"].is_string());
}
