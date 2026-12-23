//! Runs profile requests one at a time on their own thread, so that a Windows
//! prompt waiting for the user never blocks the protocol loop or stacks up. A
//! pause after each request keeps a client from asking again and again.

use crate::launch::{Launch, Outcome};
use crate::profile_file::Slot;
use std::cell::{Cell, RefCell};
use std::io;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Pause after a started load.
const PAUSE_AFTER_START: Duration = Duration::from_secs(5);
/// Pause after the first declined or failed request; it doubles with each more.
const FIRST_PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(900);
/// A declined or failed request this old no longer lengthens the next pause.
const FORGET_AFTER: Duration = Duration::from_secs(3600);

/// Starts a program and reports its outcomes in order; may block.
pub type Start = dyn Fn(&Launch, &dyn Fn(Outcome)) + Send + Sync;
/// Tells the time, on any thread.
pub type Clock = dyn Fn() -> Instant + Send + Sync;

/// How long a call waits, for the user's answer and then for the exit.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub answer: Duration,
    pub exit: Duration,
}

/// The newest request and what is known about it.
struct Request {
    slot: Slot,
    /// Each outcome with the time it was reported.
    events: Receiver<(Outcome, Instant)>,
    /// `None` while the user has not answered the prompt.
    outcome: Option<(Outcome, Instant)>,
}

impl Request {
    /// Takes in what the thread reported since the last look.
    fn refresh(&mut self, now: Instant) {
        loop {
            match self.events.try_recv() {
                Ok(event) => self.outcome = Some(event),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => return self.ended(now),
            }
        }
    }

    fn wait(&mut self, patience: Duration, clock: &Clock) {
        match self.events.recv_timeout(patience) {
            Ok(event) => self.outcome = Some(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => self.ended(clock()),
        }
    }

    /// The thread is gone; without any report the start must count as failed.
    fn ended(&mut self, now: Instant) {
        self.outcome.get_or_insert_with(|| {
            let reason = "the start ended without a result".into();
            (Outcome::Failed(reason), now)
        });
    }
}

/// A request's slot, its outcome, and how long new requests are still refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub slot: Slot,
    /// `None` while the prompt is open.
    pub outcome: Option<Outcome>,
    pub pause: Duration,
}

/// Starts requests and remembers the newest.
pub struct Requests {
    start: Arc<Start>,
    clock: Arc<Clock>,
    patience: Patience,
    newest: RefCell<Option<Request>>,
    /// Declined or failed requests in a row before the newest one.
    refused_before: Cell<u32>,
}

impl Requests {
    #[must_use]
    pub fn new(start: Arc<Start>, clock: Arc<Clock>, patience: Patience) -> Self {
        Self {
            start,
            clock,
            patience,
            newest: RefCell::new(None),
            refused_before: Cell::new(0),
        }
    }

    /// The newest request of this server, brought up to date.
    #[must_use]
    pub fn newest(&self) -> Option<Status> {
        let now = (self.clock)();
        let mut newest = self.newest.borrow_mut();
        let request = newest.as_mut()?;
        request.refresh(now);
        Some(self.status(request, now))
    }

    fn status(&self, request: &Request, now: Instant) -> Status {
        let pause = request.outcome.as_ref().map_or(Duration::ZERO, |(o, at)| {
            self.pause(o)
                .saturating_sub(now.saturating_duration_since(*at))
        });
        Status {
            slot: request.slot,
            outcome: request.outcome.as_ref().map(|(o, _)| o.clone()),
            pause,
        }
    }

    /// The whole pause that follows this outcome of the newest request.
    fn pause(&self, outcome: &Outcome) -> Duration {
        match outcome {
            Outcome::Running | Outcome::Exited(_) => PAUSE_AFTER_START,
            Outcome::Declined | Outcome::Failed(_) => {
                let factor = 2u32.saturating_pow(self.refused_before.get());
                FIRST_PAUSE.saturating_mul(factor).min(LONGEST_PAUSE)
            }
        }
    }

    /// Counts the newest request before another one takes its place.
    fn count_newest(&self) {
        let now = (self.clock)();
        let refused = match self
            .newest
            .borrow()
            .as_ref()
            .and_then(|r| r.outcome.as_ref())
        {
            Some((Outcome::Declined | Outcome::Failed(_), at))
                if now.saturating_duration_since(*at) < FORGET_AFTER =>
            {
                self.refused_before.get().saturating_add(1)
            }
            _ => 0,
        };
        self.refused_before.set(refused);
    }

    /// Starts a request, waits briefly for its outcome and returns its status.
    /// The caller checks `newest` first: no open prompt and no pause.
    pub fn begin(&self, slot: Slot, launch: Launch) -> io::Result<Status> {
        self.count_newest();
        let (report, events) = channel();
        let (start, clock) = (Arc::clone(&self.start), Arc::clone(&self.clock));
        thread::Builder::new().spawn(move || {
            // The receiver is gone only when a newer request replaced this one.
            start(&launch, &|outcome| drop(report.send((outcome, clock()))));
        })?;
        let mut request = Request {
            slot,
            events,
            outcome: None,
        };
        request.wait(self.patience.answer, &*self.clock);
        if matches!(request.outcome, Some((Outcome::Running, _))) {
            request.wait(self.patience.exit, &*self.clock);
        }
        let status = self.status(&request, (self.clock)());
        self.newest.replace(Some(request));
        Ok(status)
    }
}
