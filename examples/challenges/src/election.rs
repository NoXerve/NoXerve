//! # 1. Leader election
//!
//! **Problem.** Any worker of a group can do a job that only one may do at
//! a time: write to an outside database, drive a device. Workers crash,
//! are cut off, and come back.
//!
//! **Property.** At most one acting leader. Every effect of a leader
//! reaches the outside world through a sink, and the sink takes effects in
//! the order of the leaders' terms: once it has taken an effect of one
//! term, it takes none of an earlier term, and every term belongs to one
//! worker. After a fault heals, some worker leads again.
//!
//! **Solution.** A declared `lease`. A worker that holds it acts under its
//! fencing token, and every effect carries the token; the sink keeps a
//! [`SinkFence`]. No worker is special: every worker contends, and the
//! voters, a majority of a pinned set, grant the lease to one at a time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::{
    Lease, LeaseError, LeaseOptions, SinkFence, SinkRefusal, Token, Worker, WorkerBuilder, WorkerId,
};

/// The lease's name.
pub const LEASE: &str = "leader";

/// Declares the lease. Every worker declares it with the same options.
/// Voters need a data directory: a worker without one does not vote.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.lease_with(
        LEASE,
        LeaseOptions::new()
            .length(Duration::from_millis(1000))
            .margin(Duration::from_millis(100))
            .voters(3),
    )
}

/// An effect, as the sink took it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effect {
    /// The leader's token.
    pub token: Token,
    /// The leader.
    pub by: WorkerId,
    /// What the effect was: the number of the job it did.
    pub job: u64,
}

/// A sink outside the group, such as a database: it takes each job's
/// effect once, and refuses tokens older than the newest it took.
#[derive(Debug, Default)]
pub struct Sink {
    fence: SinkFence<u64>,
    /// What it took, in order.
    pub taken: Vec<Effect>,
    /// What it refused.
    pub refused: Vec<(Effect, SinkRefusal)>,
}

impl Sink {
    /// A sink that has taken nothing, shared by the workers.
    pub fn shared() -> Arc<Mutex<Sink>> {
        Arc::default()
    }

    /// Takes `effect`, or refuses it.
    pub fn write(&mut self, effect: Effect) -> Result<(), SinkRefusal> {
        match self.fence.accept(effect.token, effect.job) {
            Ok(()) => {
                self.taken.push(effect);
                Ok(())
            }
            Err(r) => {
                self.refused.push((effect, r));
                Err(r)
            }
        }
    }
}

/// A worker's part in the election.
#[derive(Clone)]
pub struct Leader {
    lease: Lease,
    me: WorkerId,
    sink: Arc<Mutex<Sink>>,
}

impl Leader {
    /// This worker's part, writing to `sink`.
    pub fn new(worker: &Worker, sink: Arc<Mutex<Sink>>) -> Leader {
        Leader {
            lease: worker.lease(LEASE).expect("the lease is declared"),
            me: worker.id(),
            sink,
        }
    }

    /// Contends until this worker leads, and returns its token. A worker
    /// that loses the lease contends again by itself.
    pub async fn campaign(&self) -> Result<Token, LeaseError> {
        loop {
            match self.lease.acquire().await {
                Err(LeaseError::Timeout) => continue,
                other => return other,
            }
        }
    }

    /// Does `job` if this worker leads: the effect carries the token it
    /// leads under. `None` if it does not lead.
    pub fn act(&self, job: u64) -> Option<Result<(), SinkRefusal>> {
        let token = self.lease.held()?;
        Some(self.sink.lock().expect("sink lock").write(Effect {
            token,
            by: self.me,
            job,
        }))
    }

    /// The lease, to watch or release it.
    pub fn lease(&self) -> &Lease {
        &self.lease
    }
}

/// Checks what a sink took: terms in order, and each term of one worker.
pub fn check(sink: &Sink) -> Result<(), String> {
    for pair in sink.taken.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b.token < a.token {
            return Err(format!("{b:?} taken after the newer {a:?}"));
        }
        if b.token == a.token && b.by != a.by {
            return Err(format!("one term, two leaders: {a:?} and {b:?}"));
        }
    }
    Ok(())
}
