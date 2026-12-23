//! Runs profile requests one at a time on their own thread, so that a Windows
//! prompt waiting for the user never blocks the protocol loop or stacks up.

use crate::launch::{Launch, Outcome};
use crate::profile_file::Slot;
use std::cell::RefCell;
use std::io;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Starts a program and reports its outcomes in order; may block.
pub type Start = dyn Fn(&Launch, &dyn Fn(Outcome)) + Send + Sync;

/// How long a call waits, for the user's answer and then for the exit.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub answer: Duration,
    pub exit: Duration,
}

/// The newest request and what is known about it.
struct Request {
    slot: Slot,
    events: Receiver<Outcome>,
    /// `None` while the user has not answered the prompt.
    outcome: Option<Outcome>,
}

impl Request {
    /// Takes in what the thread reported since the last look.
    fn refresh(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(outcome) => self.outcome = Some(outcome),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => return self.ended(),
            }
        }
    }

    fn wait(&mut self, patience: Duration) {
        match self.events.recv_timeout(patience) {
            Ok(outcome) => self.outcome = Some(outcome),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => self.ended(),
        }
    }

    /// The thread is gone; without any report the start must count as failed.
    fn ended(&mut self) {
        self.outcome
            .get_or_insert_with(|| Outcome::Failed("the start ended without a result".into()));
    }
}

/// A request's slot and outcome; the outcome is `None` while the prompt is open.
pub type Status = (Slot, Option<Outcome>);

/// Starts requests and remembers the newest.
pub struct Requests {
    start: Arc<Start>,
    patience: Patience,
    newest: RefCell<Option<Request>>,
}

impl Requests {
    #[must_use]
    pub fn new(start: Arc<Start>, patience: Patience) -> Self {
        Self {
            start,
            patience,
            newest: RefCell::new(None),
        }
    }

    /// The newest request of this server, brought up to date.
    #[must_use]
    pub fn newest(&self) -> Option<Status> {
        let mut newest = self.newest.borrow_mut();
        let request = newest.as_mut()?;
        request.refresh();
        Some((request.slot, request.outcome.clone()))
    }

    /// The slot whose prompt is still open, if any.
    #[must_use]
    pub fn waiting(&self) -> Option<Slot> {
        self.newest()
            .and_then(|(slot, outcome)| outcome.is_none().then_some(slot))
    }

    /// Starts a request and waits briefly for its outcome. The caller checks
    /// `waiting` first.
    pub fn begin(&self, slot: Slot, launch: Launch) -> io::Result<Option<Outcome>> {
        let (report, events) = channel();
        let start = Arc::clone(&self.start);
        thread::Builder::new().spawn(move || {
            // The receiver is gone only when a newer request replaced this one.
            start(&launch, &|outcome| drop(report.send(outcome)));
        })?;
        let mut request = Request {
            slot,
            events,
            outcome: None,
        };
        request.wait(self.patience.answer);
        if request.outcome == Some(Outcome::Running) {
            request.wait(self.patience.exit);
        }
        let outcome = request.outcome.clone();
        self.newest.replace(Some(request));
        Ok(outcome)
    }
}
