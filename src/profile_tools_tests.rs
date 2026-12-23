//! Behaviour of the profile tools through the protocol, with a made-up
//! installation. Nothing here can start a program.

use crate::consent::NoPrompt;
use crate::history::History;
use crate::launch::{Launch, Outcome};
use crate::layout::fixture::build;
use crate::profile_file::fixture::{CARD, EMPTY_CARD};
use crate::profile_tools::ProfileAccess;
use crate::requests::{Patience, Requests};
use crate::rpc::handle;
use crate::shm::ShmError;
use crate::tools::Ctx;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NOW_S: u32 = 1_700_000_000;
const CARD_ID: &str = "VEN_1111&DEV_0001&SUBSYS_00000001&REV_00&BUS_1&DEV_0&FN_0";
const EMPTY_ID: &str = "VEN_1111&DEV_0002&SUBSYS_00000002&REV_00&BUS_2&DEV_0&FN_0";
const NO_FILE_ID: &str = "VEN_1111&DEV_0003&SUBSYS_00000003&REV_00&BUS_3&DEV_0&FN_0";
const DENIED_ID: &str = "VEN_1111&DEV_0004&SUBSYS_00000004&REV_00&BUS_4&DEV_0&FN_0";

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
type Check = fn() -> Result<(), NoPrompt>;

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

/// A server with a fake launcher, and the starts asked of it.
struct Bench {
    ctx: Ctx,
    starts: Arc<Mutex<Vec<Launch>>>,
    /// The time as the requests see it; it moves only when a test says so.
    time: Arc<Mutex<Instant>>,
}

impl Bench {
    /// `outcomes` runs in place of the real start, on the request's thread.
    fn new(
        read: Read,
        answer: Duration,
        outcomes: impl Fn(&dyn Fn(Outcome)) + Send + Sync + 'static,
    ) -> Self {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&starts);
        let start = move |launch: &Launch, report: &dyn Fn(Outcome)| {
            log.lock().expect("log").push(launch.clone());
            outcomes(report);
        };
        let time = Arc::new(Mutex::new(Instant::now()));
        let clock = Arc::clone(&time);
        let clock = move || *clock.lock().expect("time");
        let patience = Patience { answer, exit: LONG };
        let access = ProfileAccess {
            installed_exe: || Ok(install_folder().join("MSIAfterburner.exe")),
            prompt_expected: || Ok(()),
            read_file,
            requests: Requests::new(Arc::new(start), Arc::new(clock), patience),
        };
        Self {
            ctx: ctx(read, Some(access)),
            starts,
            time,
        }
    }

    /// The user approves at once and the process ends well.
    fn approving(read: Read) -> Self {
        Self::new(read, LONG, |report| {
            report(Outcome::Running);
            report(Outcome::Exited(Some(0)));
        })
    }

    /// The prompt stays open until the test sends the user's answer.
    fn prompting() -> (Self, Sender<Outcome>) {
        let (answer, answers) = channel();
        let answers = Mutex::new(answers);
        let bench = Self::new(ONE_CARD, Duration::from_millis(20), move |report| {
            if let Ok(outcome) = answers.lock().expect("answers").recv() {
                report(outcome);
            }
        });
        (bench, answer)
    }

    fn pass(&self, seconds: u64) {
        *self.time.lock().expect("time") += Duration::from_secs(seconds);
    }

    fn apply(&self, args: &Value) -> Value {
        call(&self.ctx, "afterburner_apply_profile", args)
    }

    fn last_request(&self) -> Value {
        call(&self.ctx, "afterburner_profiles", &json!({}))["structuredContent"]["last_request"]
            .clone()
    }

    fn starts(&self) -> Vec<Launch> {
        self.starts.lock().expect("log").clone()
    }

    /// `last_request` once its status is no longer the open prompt.
    fn answered(&self) -> Value {
        let deadline = Instant::now() + LONG;
        loop {
            let last = self.last_request();
            if last["status"] != "waiting_for_user" || Instant::now() > deadline {
                return last;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Far longer than any fake needs; a test that waits it out has failed.
const LONG: Duration = Duration::from_secs(10);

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

/// The error message of a failed call.
fn error(result: &Value) -> String {
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"]
        .as_str()
        .expect("message")
        .to_owned()
}

/// Applies with these arguments, asserts that nothing was started, and returns
/// the message.
fn refused(read: Read, args: &Value) -> String {
    let bench = Bench::approving(read);
    let message = error(&bench.apply(args));
    assert_eq!(bench.starts(), [], "nothing started");
    message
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

    let open = tools(&Bench::approving(ONE_CARD).ctx);
    assert_eq!(open.as_array().map(Vec::len), Some(5));
    assert_eq!(open[3]["annotations"]["readOnlyHint"], true);
    assert_eq!(open[4]["name"], "afterburner_apply_profile");
    assert_eq!(
        open[4]["annotations"],
        json!({
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": false,
            "openWorldHint": false,
        })
    );
    let description = open[4]["description"].as_str().expect("description");
    assert!(description.contains("approve a Windows administrator prompt"));
    let properties = open[4]["inputSchema"]["properties"]
        .as_object()
        .expect("properties");
    assert_eq!(properties.keys().collect::<Vec<_>>(), ["slot"]);
}

#[test]
fn an_approved_request_starts_afterburner_once_and_claims_no_success() {
    let bench = Bench::approving(ONE_CARD);
    let result = bench.apply(&json!({ "slot": 1 }));
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        bench.starts(),
        [Launch {
            program: install_folder().join("MSIAfterburner.exe"),
            arguments: "-Profile1".into(),
            verb: Some("runas"),
        }]
    );
    let out = &result["structuredContent"];
    assert_eq!(out["requested_slot"], 1);
    assert_eq!(out["status"], "started");
    assert_eq!(out["applied_confirmed"], false);
    let message = out["message"].as_str().expect("message");
    assert!(message.contains("Windows allowed the start"), "{message}");
    assert!(!message.contains("user approved"), "{message}");
    assert_eq!(out["process"], json!({ "state": "exited", "exit_code": 0 }));
    assert_eq!(out["saved_settings"][0]["power_limit_percent"], 90);
}

#[test]
fn an_open_prompt_returns_waiting_and_other_calls_go_on() {
    let (bench, answer) = Bench::prompting();
    assert_eq!(bench.last_request(), Value::Null, "nothing asked yet");
    let result = bench.apply(&json!({ "slot": 1 }));
    assert_eq!(result["isError"], false, "{result}");
    let out = &result["structuredContent"];
    assert_eq!(out["status"], "waiting_for_user");
    assert_eq!(out["applied_confirmed"], false);
    assert!(out["message"]
        .as_str()
        .expect("message")
        .contains("approval on the PC's screen"));
    assert_eq!(out["new_request_in_seconds"], 0);
    let status = call(&bench.ctx, "afterburner_status", &json!({}));
    assert_eq!(status["structuredContent"]["available"], true);
    assert_eq!(bench.last_request()["status"], "waiting_for_user");

    answer.send(Outcome::Running).expect("thread waits");
    let last = bench.answered();
    assert_eq!(last["status"], "started");
    assert_eq!(last["process"], json!({ "state": "running" }));
}

#[test]
fn a_second_call_never_stacks_a_prompt() {
    let (bench, answer) = Bench::prompting();
    bench.apply(&json!({ "slot": 1 }));
    let again = bench.apply(&json!({ "slot": 1 }));
    assert_eq!(again["structuredContent"]["status"], "waiting_for_user");
    // Slot 2 is empty: the open prompt is reported before the slot is looked at.
    let other = error(&bench.apply(&json!({ "slot": 2 })));
    assert!(other.contains("prompt for slot 1 is still open"), "{other}");
    assert_eq!(bench.starts().len(), 1);

    answer.send(Outcome::Declined).expect("thread waits");
    let last = bench.answered();
    assert_eq!(last["status"], "declined");
    assert!(last.get("process").is_none());
    let soon = error(&bench.apply(&json!({ "slot": 1 })));
    assert!(soon.contains("no new one is accepted for 60 s"), "{soon}");
    assert_eq!(
        bench.starts().len(),
        1,
        "no new prompt right after the answer"
    );
}

#[test]
fn declined_and_failed_requests_pause_all_slots_ever_longer() {
    for outcome in [Outcome::Declined, Outcome::Failed("made-up reason".into())] {
        let bench = Bench::new(ONE_CARD, LONG, move |report| report(outcome.clone()));
        let slot = json!({ "slot": 1 });
        for (round, pause) in [60, 120, 240, 480, 900, 900].into_iter().enumerate() {
            let message = error(&bench.apply(&slot));
            assert!(
                message.contains(&format!("accepted for {pause} s")),
                "{message}"
            );
            assert_eq!(bench.starts().len(), round + 1);
            assert_eq!(bench.last_request()["new_request_in_seconds"], pause);
            bench.pass(pause - 1);
            for slot in [1, 2] {
                let early = error(&bench.apply(&json!({ "slot": slot })));
                assert!(early.contains("accepted for 1 s"), "{early}");
            }
            assert_eq!(bench.starts().len(), round + 1, "still paused");
            bench.pass(1);
        }
        bench.pass(3600);
        let fresh = error(&bench.apply(&slot));
        assert!(fresh.contains("accepted for 60 s"), "forgotten: {fresh}");
    }
}

#[test]
fn the_pause_counts_from_the_answer_not_from_the_next_look() {
    let (answer, answers) = channel::<()>();
    let (reported, reports) = channel();
    let answers = Mutex::new(answers);
    let bench = Bench::new(ONE_CARD, Duration::from_millis(20), move |report| {
        answers.lock().expect("answers").recv().expect("an answer");
        report(Outcome::Declined);
        reported.send(()).expect("the test waits");
    });
    let result = bench.apply(&json!({ "slot": 1 }));
    assert_eq!(result["structuredContent"]["status"], "waiting_for_user");
    answer.send(()).expect("thread waits");
    reports.recv_timeout(LONG).expect("the answer is reported");
    // Nothing has looked at the outcome yet.
    bench.pass(20);
    let last = bench.last_request();
    assert_eq!(last["status"], "declined");
    assert_eq!(last["new_request_in_seconds"], 40);
}

#[test]
fn a_started_load_allows_another_after_a_few_seconds() {
    let bench = Bench::approving(ONE_CARD);
    let slot = json!({ "slot": 1 });
    bench.apply(&slot);
    assert!(error(&bench.apply(&slot)).contains("wait 5 s"));
    bench.pass(5);
    assert_eq!(bench.apply(&slot)["isError"], false);
    assert_eq!(bench.starts().len(), 2);
}

#[test]
fn no_profile_is_requested_when_windows_would_not_ask() {
    let checks: [(Check, &str); 4] = [
        (|| Err(NoPrompt::Elevated), "administrator rights"),
        (|| Err(NoPrompt::UacOff), "User Account Control is off"),
        (|| Err(NoPrompt::SilentPolicy), "without prompting"),
        (
            || Err(NoPrompt::Unknown("made-up reason".into())),
            "made-up reason",
        ),
    ];
    for (check, reason) in checks {
        let mut bench = Bench::approving(ONE_CARD);
        let access = bench.ctx.profiles.as_mut().expect("allowed");
        access.prompt_expected = check;
        let message = error(&bench.apply(&json!({ "slot": 1 })));
        assert!(message.contains(reason), "{message}");
        assert_eq!(bench.starts(), []);
        assert_eq!(bench.last_request(), Value::Null, "listing still works");
    }
}

#[test]
fn the_last_request_is_reported_after_afterburner_closed() {
    let (mut bench, answer) = Bench::prompting();
    bench.apply(&json!({ "slot": 1 }));
    bench.ctx.read = || Ok(mapping(&[CARD_ID], NOW_S - 60));
    answer.send(Outcome::Declined).expect("thread waits");
    assert_eq!(bench.answered()["status"], "declined");
    let list = call(&bench.ctx, "afterburner_profiles", &json!({}));
    assert_eq!(list["isError"], false);
    let out = &list["structuredContent"];
    assert_eq!(out["available"], false);
    assert!(out["reason"].as_str().expect("reason").contains("60 s ago"));
    assert!(out.get("slots").is_none());
}

#[test]
fn a_declined_or_failed_start_is_an_error() {
    let slot = json!({ "slot": 1 });
    let declined = Bench::new(ONE_CARD, LONG, |report| report(Outcome::Declined));
    let message = error(&declined.apply(&slot));
    assert!(message.contains("declined"), "{message}");
    assert!(message.contains("no profile was loaded"), "{message}");

    let failed = Bench::new(ONE_CARD, LONG, |report| {
        report(Outcome::Failed("made-up reason".into()));
    });
    assert!(error(&failed.apply(&slot)).contains("made-up reason"));
    let silent = Bench::new(ONE_CARD, LONG, |_| {});
    assert!(error(&silent.apply(&slot)).contains("without a result"));
    assert_eq!(silent.last_request()["status"], "failed");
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
        assert!(refused(ONE_CARD, &args).contains("slot"), "refused: {args}");
    }
}

#[test]
fn empty_and_unreadable_slots_are_refused() {
    for slot in [2, 3] {
        assert!(refused(ONE_CARD, &json!({ "slot": slot })).contains("is empty"));
    }
    for slot in [4, 5] {
        assert!(refused(ONE_CARD, &json!({ "slot": slot })).contains("cannot be checked"));
    }
    let no_file = || Ok(mapping(&[NO_FILE_ID], NOW_S));
    assert!(refused(no_file, &json!({ "slot": 1 })).contains("is empty"));
    let denied = || Ok(mapping(&[DENIED_ID], NOW_S));
    assert!(refused(denied, &json!({ "slot": 1 })).contains("could not be read"));
}

#[test]
fn a_gpu_id_cannot_name_a_file_elsewhere() {
    for read in [
        (|| Ok(mapping(&["VEN_1/../../secret"], NOW_S))) as Read,
        || Ok(mapping(&[r"VEN_1\..\..\secret"], NOW_S)),
        || Ok(mapping(&["VEN_1:stream"], NOW_S)),
        || Ok(mapping(&[""], NOW_S)),
    ] {
        assert!(refused(read, &json!({ "slot": 1 })).contains("no usable ID"));
    }
}

#[test]
fn afterburner_must_be_running() {
    let closed = || Err(ShmError::NotRunning);
    assert!(refused(closed, &json!({ "slot": 1 })).contains("not running"));
    let left_over = || Ok(mapping(&[CARD_ID], NOW_S - 60));
    assert!(refused(left_over, &json!({ "slot": 1 })).contains("60 s ago"));
    let no_gpu = || Ok(mapping(&[], NOW_S));
    assert!(refused(no_gpu, &json!({ "slot": 1 })).contains("no GPU"));
}

#[test]
fn one_saved_card_is_enough_but_an_unreadable_one_stops_the_call() {
    let mixed = || Ok(mapping(&[EMPTY_ID, CARD_ID], NOW_S));
    let bench = Bench::approving(mixed);
    let result = bench.apply(&json!({ "slot": 1 }));
    assert_eq!(bench.starts().len(), 1, "one start for all cards");
    let saved = &result["structuredContent"]["saved_settings"];
    assert_eq!(saved[0]["state"], "empty");
    assert_eq!(saved[1]["state"], "saved");

    let denied = || Ok(mapping(&[CARD_ID, DENIED_ID], NOW_S));
    assert!(refused(denied, &json!({ "slot": 1 })).contains("GPU 1"));
}

#[test]
fn listing_shows_every_slot_and_starts_nothing() {
    let bench = Bench::approving(ONE_CARD);
    let result = call(&bench.ctx, "afterburner_profiles", &json!({}));
    assert_eq!(bench.starts(), []);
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
