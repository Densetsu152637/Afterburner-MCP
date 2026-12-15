//! `afterburner-mcp`: a read-only MCP server over stdio for MSI Afterburner's
//! hardware monitoring shared memory. It opens no network socket.

mod history;
mod layout;
mod rpc;
mod shm;
mod source;
mod tools;
mod view;

#[cfg(test)]
mod tools_tests;

use history::History;
use std::io::{self, BufRead, Write};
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
    if let Ok(snap) = shm::read().and_then(|buf| layout::parse(&buf).map_err(shm::ShmError::Layout))
    {
        history
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(&snap, now_ms());
    }
}

fn main() -> io::Result<()> {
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
    };
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        if let Some(response) = rpc::handle(&ctx, &line?) {
            writeln!(out, "{response}")?;
            out.flush()?;
        }
    }
    Ok(())
}
