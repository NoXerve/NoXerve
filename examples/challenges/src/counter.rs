//! # 3. Distributed counter, two ways
//!
//! **Problem.** Workers count events (page views, items sold) into one
//! total.
//!
//! **Property.** For the merge counter: no increment is lost, every side of
//! a partition keeps counting, and once the workers can reach each other
//! every worker reads the same total, the number of increments. For the
//! linearizable counter: every read returns a value no smaller than every
//! read before it, and the total equals the increments that succeeded,
//! plus some of those whose outcome is unknown.
//!
//! **Solution.**
//!
//! - [`MergeCounter`]: a grow-only counter as a `map` pattern. Each start
//!   of a worker counts under a key of its own, `<worker>/<life>`, and
//!   writes its whole running count there: one writer per key, so the last
//!   writer always holds the largest count. The total is the sum over the
//!   keys, kept up to date by a watch.
//! - [`CasCounter`]: a `register` incremented by compare-and-set: read the
//!   value, swap it for one more, and start over when another worker got
//!   there first.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_runtime::watch::Change;
use noxerve_runtime::{Failure, FailureKind, Store, Swap, Value, Worker, WorkerBuilder};
use tokio::sync::Notify;

use crate::values::{int, int_of};

/// The map the merge counter lives in.
pub const COUNTS: &str = "counts";

/// The register the linearizable counter lives in.
pub const TOTAL: &str = "total";

/// Declares both counters.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(COUNTS).register(TOTAL)
}

/// A grow-only counter that merges.
pub struct MergeCounter {
    counts: Store,
    key: Vec<u8>,
    mine: AtomicI64,
    total: Arc<Mutex<BTreeMap<Vec<u8>, i64>>>,
    /// Wakes whoever waits on a count that reached this worker.
    pub news: Arc<Notify>,
    _watch: tokio::task::JoinHandle<()>,
}

impl MergeCounter {
    /// The counter on `worker`, for this start of it. `life` must differ
    /// between starts of one worker: a program draws it at random, or
    /// keeps a count of its starts.
    pub fn new(worker: &Worker, life: u64) -> Result<MergeCounter, Failure> {
        let counts = worker.map(COUNTS)?;
        let mut watch = counts.watch(b"", None)?;
        let total: Arc<Mutex<BTreeMap<Vec<u8>, i64>>> = Arc::default();
        let seen = total.clone();
        let news = Arc::new(Notify::new());
        let wake = news.clone();
        let task = tokio::spawn(async move {
            while let Some(batch) = watch.next().await {
                {
                    let mut seen = seen.lock().expect("counts lock");
                    for change in batch.changes {
                        if let Change::Put { key, value } = change
                            && let Ok(n) = int(&value.value)
                        {
                            seen.insert(key, n);
                        }
                    }
                }
                wake.notify_waiters();
            }
        });
        Ok(MergeCounter {
            counts,
            key: format!("{}/{life:016x}", worker.id()).into_bytes(),
            mine: AtomicI64::new(0),
            total,
            news,
            _watch: task,
        })
    }

    /// Counts one more. It never waits for another worker.
    pub async fn increment(&self) -> Result<(), Failure> {
        let n = self.mine.fetch_add(1, Ordering::SeqCst) + 1;
        self.counts.put(&self.key, &Value::Int(n), vec![]).await
    }

    /// The total this worker has seen: its own count, and every other
    /// start's that has reached it.
    pub fn read(&self) -> i64 {
        let mut seen = self.total.lock().expect("counts lock").clone();
        let mine = self.mine.load(Ordering::SeqCst);
        let entry = seen.entry(self.key.clone()).or_default();
        *entry = (*entry).max(mine);
        seen.values().sum()
    }
}

/// How an increment of the linearizable counter ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It took effect: the counter moved from this value to one more.
    Done(i64),
    /// It may or may not have taken effect.
    Unknown,
}

/// A counter that is one register.
pub struct CasCounter {
    total: Store,
}

impl CasCounter {
    /// The counter on `worker`.
    pub fn new(worker: &Worker) -> Result<CasCounter, Failure> {
        Ok(CasCounter {
            total: worker.register(TOTAL)?,
        })
    }

    /// Adds one: a compare-and-set from the value read, repeated while
    /// other workers change it. Fails when no majority answers.
    pub async fn increment(&self) -> Result<Outcome, Failure> {
        let mut current = int_of(self.total.get(b"n").await?)?;
        loop {
            let next = current.unwrap_or(0) + 1;
            let expected = current.map(Value::Int);
            match self
                .total
                .compare_and_set(b"n", expected.as_ref(), Some(&Value::Int(next)), vec![])
                .await
            {
                Ok(Swap::Done) => return Ok(Outcome::Done(next - 1)),
                Ok(Swap::Found(found)) => current = int_of(found)?,
                // Contention, or no answer in time: the swap may have
                // happened.
                Err(f) if matches!(f.kind, FailureKind::Failed | FailureKind::Timeout) => {
                    return Ok(Outcome::Unknown);
                }
                Err(f) => return Err(f),
            }
        }
    }

    /// The value.
    pub async fn read(&self) -> Result<i64, Failure> {
        Ok(int_of(self.total.get(b"n").await?)?.unwrap_or(0))
    }
}
