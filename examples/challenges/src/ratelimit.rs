//! # 15. Rate limiting across workers
//!
//! **Problem.** A service may admit at most `L` requests per period in
//! total, whichever workers they reach: a quota for a downstream system.
//!
//! **Property.** Safety: the workers together never admit more than `L`
//! requests in one period, whatever crashes or partitions happen. Use: when
//! nothing fails, they admit close to `L`.
//!
//! **Solution.** A period is a number, not a span of time: a new period
//! starts when a program advances it, for example the holder of a lease on
//! its own clock. Its budget is a `register` holding the tokens left; a
//! worker takes a chunk of tokens by compare-and-set and admits requests
//! from its chunk without asking anyone. A crashed worker's unused tokens
//! are lost, which only admits less.
//!
//! [`SplitLimiter`] shows the alternative without coordination, each worker
//! admitting `L / n` for the `n` workers in its view: during a partition
//! the side that drops the others sees fewer workers, and together the
//! sides admit more than `L`.

use std::sync::Mutex;

use noxerve_runtime::{Failure, FailureKind, Store, Swap, Value, Worker, WorkerBuilder};

use crate::values::int_of;

/// The register that holds each period's budget.
pub const BUDGET: &str = "budget";

/// Declares the register.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.register(BUDGET)
}

/// Admits requests from chunks taken from the period's budget.
pub struct Limiter {
    budget: Store,
    key: Vec<u8>,
    limit: i64,
    chunk: i64,
    tokens: Mutex<i64>,
}

impl Limiter {
    /// A limiter on `worker` for `period`, of `limit` requests in all,
    /// taking `chunk` tokens at a time.
    pub fn new(worker: &Worker, period: u64, limit: i64, chunk: i64) -> Result<Limiter, Failure> {
        Ok(Limiter {
            budget: worker.register(BUDGET)?,
            key: format!("period/{period}").into_bytes(),
            limit,
            chunk,
            tokens: Mutex::new(0),
        })
    }

    /// Whether to admit one request.
    pub async fn admit(&self) -> Result<bool, Failure> {
        if self.take_local() {
            return Ok(true);
        }
        let mut left = int_of(self.budget.get(&self.key).await?)?;
        loop {
            let have = left.unwrap_or(self.limit);
            if have == 0 {
                return Ok(false);
            }
            let take = have.min(self.chunk);
            let expected = left.map(Value::Int);
            match self
                .budget
                .compare_and_set(
                    &self.key,
                    expected.as_ref(),
                    Some(&Value::Int(have - take)),
                    vec![],
                )
                .await
            {
                Ok(Swap::Done) => {
                    *self.tokens.lock().expect("tokens lock") += take - 1;
                    return Ok(true);
                }
                Ok(Swap::Found(found)) => left = int_of(found)?,
                // Another worker's swap came at the same time, and this one
                // may or may not have taken effect: the chunk is given up,
                // which admits less, never more.
                Err(f) if f.kind == FailureKind::Failed => {
                    left = int_of(self.budget.get(&self.key).await?)?;
                }
                Err(f) => return Err(f),
            }
        }
    }

    fn take_local(&self) -> bool {
        let mut tokens = self.tokens.lock().expect("tokens lock");
        if *tokens > 0 {
            *tokens -= 1;
            true
        } else {
            false
        }
    }
}

/// Admits `L / n` requests per worker, for the `n` workers it sees.
pub struct SplitLimiter {
    worker: Worker,
    limit: i64,
    admitted: Mutex<i64>,
}

impl SplitLimiter {
    /// A limiter on `worker` of `limit` requests in all.
    pub fn new(worker: &Worker, limit: i64) -> SplitLimiter {
        SplitLimiter {
            worker: worker.clone(),
            limit,
            admitted: Mutex::new(0),
        }
    }

    /// Whether to admit one request.
    pub fn admit(&self) -> bool {
        let share = self.limit / self.worker.peers().len() as i64;
        let mut admitted = self.admitted.lock().expect("admitted lock");
        if *admitted < share {
            *admitted += 1;
            true
        } else {
            false
        }
    }
}
