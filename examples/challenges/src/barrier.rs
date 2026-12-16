//! # 11. Barrier
//!
//! **Problem.** `n` workers each finish a phase of work, and none may start
//! the next phase before all have finished this one.
//!
//! **Property.** No worker passes the barrier of a round before every one
//! of the `n` has arrived at it; once all have arrived, every live worker
//! passes. A worker that arrived and then restarted still counts as
//! arrived.
//!
//! **Solution.** Arriving is a fact, written to a `map` under the round
//! and the worker (`<round>/<worker>`); waiting is a watch of the round's
//! prefix until it holds `n` arrivals. The set of arrivals only grows, so
//! a worker that has seen `n` of them has seen what is true for good: no
//! coordination is needed beyond the map.

use std::collections::BTreeSet;

use noxerve_runtime::watch::Change;
use noxerve_runtime::{Failure, FailureKind, Value, Worker, WorkerBuilder};

/// The map the arrivals live in.
pub const ARRIVALS: &str = "arrivals";

/// Declares the map.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(ARRIVALS)
}

/// Marks `worker` as arrived at `round`.
pub async fn arrive(worker: &Worker, round: u64) -> Result<(), Failure> {
    let key = format!("{round:010}/{}", worker.id());
    worker
        .map(ARRIVALS)?
        .put(key.as_bytes(), &Value::Bool(true), vec![])
        .await
}

/// Waits until `n` workers have arrived at `round`.
pub async fn wait(worker: &Worker, round: u64, n: usize) -> Result<(), Failure> {
    let prefix = format!("{round:010}/");
    let mut watch = worker.map(ARRIVALS)?.watch(prefix.as_bytes(), None)?;
    let mut arrived = BTreeSet::new();
    while arrived.len() < n {
        let batch = watch
            .next()
            .await
            .ok_or_else(|| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        for change in batch.changes {
            if let Change::Put { key, .. } = change {
                arrived.insert(key);
            }
        }
    }
    Ok(())
}
