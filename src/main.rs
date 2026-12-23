//! `afterburner-mcp`: an MCP server over stdio for MSI Afterburner's hardware
//! monitoring shared memory. It is read-only unless started with
//! `--allow-profiles`, and opens no network socket.

mod cli;
mod consent;
mod history;
mod launch;
mod layout;
mod profile_file;
mod profile_tools;
mod requests;
mod rpc;
mod shm;
mod source;
mod tools;
mod view;
#[cfg(windows)]
mod win;

#[cfg(test)]
mod profile_tools_tests;
#[cfg(test)]
mod tools_tests;

use history::History;
use std::io::{self, BufRead, BufReader, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// History kept, matching the afterburner_history limit.
const WINDOW_MS: u64 = 600_000;
/// How often the sampler checks for a new Afterburner poll.
const SAMPLE_EVERY: Duration = Duration::from_millis(500);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Records each new Afterburner poll; read errors (Afterburner closed) skip a tick.
fn sample(history: &Mutex<History>) {
    if let Ok(snap) = shm::snapshot(shm::read) {
        history
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(&snap, now_ms());
    }
}

fn main() -> io::Result<ExitCode> {
    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(options) => options,
        Err(err) => {
            eprintln!("afterburner-mcp: {err}");
            return Ok(ExitCode::from(2));
        }
    };
    let history = Arc::new(Mutex::new(History::new(WINDOW_MS)));
    let sampler = Arc::clone(&history);
    // Daemon thread: it ends with the process when stdin closes.
    thread::spawn(move || loop {
        sample(&sampler);
        thread::sleep(SAMPLE_EVERY);
    });
    let ctx = tools::Ctx {
        history,
        read: shm::read,
        now_ms,
        profiles: options
            .allow_profiles
            .then(profile_tools::ProfileAccess::system),
    };
    let mut out = io::stdout().lock();
    let mut input = BufReader::new(io::stdin().lock());
    let mut line = Vec::with_capacity(4096);
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break; // stdin closed: the client is gone.
        }
        // A line that is not UTF-8 is answered as a parse error, not fatal.
        let response = std::str::from_utf8(&line)
            .map_or_else(|_| Some(rpc::parse_error()), |text| rpc::handle(&ctx, text));
        if let Some(response) = response {
            writeln!(out, "{response}")?;
            out.flush()?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
