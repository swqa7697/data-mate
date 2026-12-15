//! Shared operation admission for database sessions and isolated diagnostics.
mod database;
mod diagnostic;
pub use diagnostic::{DatabaseError, Failure, Stage};
mod operation;
pub use database::DatabaseConnection;
pub use operation::Operation;
mod registry;
pub use registry::{Physical, Registry};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const MAX_ACTIVE: usize = 32;
pub const MAX_WAITING: usize = 128;
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Counts {
    active: usize,
    waiting: usize,
}

#[derive(Default)]
pub struct Admission {
    counts: Mutex<Counts>,
    changed: Condvar,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Active,
    Finished,
}

pub struct Ticket {
    gate: Arc<Admission>,
    state: State,
    deadline: Instant,
}

impl Admission {
    pub fn request(self: &Arc<Self>) -> Option<Ticket> {
        let mut counts = self.counts.lock().unwrap();
        let state = if counts.active < MAX_ACTIVE {
            counts.active += 1;
            State::Active
        } else if counts.waiting < MAX_WAITING {
            counts.waiting += 1;
            State::Waiting
        } else {
            return None;
        };
        Some(Ticket {
            gate: self.clone(),
            state,
            deadline: Instant::now() + WAIT_TIMEOUT,
        })
    }

    pub fn usage(&self) -> (usize, usize) {
        let counts = self.counts.lock().unwrap();
        (counts.active, counts.waiting)
    }
}

impl Ticket {
    fn claim(&mut self, counts: &mut Counts) -> bool {
        if self.state == State::Waiting && counts.active < MAX_ACTIVE {
            counts.waiting -= 1;
            counts.active += 1;
            self.state = State::Active;
        }
        self.state == State::Active
    }

    pub(crate) fn acquire(&mut self, op: &Operation) -> Result<(), String> {
        let gate = self.gate.clone();
        let wake = gate.clone();
        let _watch = op.watch(move || {
            let _guard = wake.counts.lock().unwrap();
            wake.changed.notify_all();
        })?;
        let mut counts = gate.counts.lock().unwrap();
        loop {
            op.check()?;
            if self.claim(&mut counts) {
                return Ok(());
            }
            let left = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or("RESOURCE_LIMIT")?;
            (counts, _) = gate.changed.wait_timeout(counts, left).unwrap();
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut counts = self.gate.counts.lock().unwrap();
        match self.state {
            State::Active => {
                counts.active -= 1;
                self.gate.changed.notify_one();
            }
            State::Waiting => counts.waiting -= 1,
            State::Finished => {}
        }
        self.state = State::Finished;
    }
}
