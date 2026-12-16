//! # 7. Sharded cache with consistent placement
//!
//! **Problem.** A cache of expensive results is spread over the workers:
//! each key is cached on one worker, so the workers' memory adds up, and a
//! call for a key goes where its result is. Workers join and leave.
//!
//! **Property.** Every worker sends a key to the same worker while their
//! views agree, and when one worker joins or leaves, only the keys it wins
//! or loses move: about one in `n`, and no key moves between two workers
//! that stayed.
//!
//! **Solution.** A call with a key (`call_key`) goes to the worker that
//! placement ranks first for the key. Placement is rendezvous hashing over
//! the view, computed by every worker with no message. The cache itself is
//! each worker's own memory, not declared state: it is a cache, and
//! losing it costs only recomputation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use noxerve_runtime::{Failure, Functions, Law, Reply, Value, Worker, WorkerBuilder};

use crate::values::{field, int, record};

/// What a worker's cache did.
#[derive(Debug, Default)]
pub struct Stats {
    /// Keys answered from memory.
    pub hits: u64,
    /// Keys computed.
    pub misses: u64,
}

/// Declares the cache's function, with `stats` to count into. A cached
/// read changes nothing: read-only, so the runtime library may retry it on
/// the next worker in rank.
pub fn declare(b: WorkerBuilder, stats: Arc<Mutex<Stats>>) -> WorkerBuilder {
    let memory: Arc<Mutex<HashMap<String, i64>>> = Arc::default();
    b.functions(
        Functions::new().add_with("cache.get", Law::ReadOnly, move |req| {
            let (memory, stats) = (memory.clone(), stats.clone());
            async move {
                let key = req.text(0)?.to_string();
                let cached = memory.lock().expect("memory lock").get(&key).copied();
                let value = match cached {
                    Some(v) => {
                        stats.lock().expect("stats lock").hits += 1;
                        v
                    }
                    None => {
                        let v = expensive(&key);
                        memory.lock().expect("memory lock").insert(key, v);
                        stats.lock().expect("stats lock").misses += 1;
                        v
                    }
                };
                Ok(Reply::new(record([
                    ("value", Value::Int(value)),
                    ("by", Value::Int(req.worker.id() as i64)),
                ])))
            }
        }),
    )
}

/// The result to cache: anything deterministic.
fn expensive(key: &str) -> i64 {
    key.bytes()
        .fold(7i64, |h, b| h.wrapping_mul(31).wrapping_add(b.into()))
}

/// Gets `key` through `worker`: the value, and the worker that answered.
pub async fn get(worker: &Worker, key: &str) -> Result<(i64, u64), Failure> {
    let r = worker
        .call_key(
            key.as_bytes(),
            "cache.get",
            vec![Value::Text(key.into())],
            vec![],
        )
        .await?;
    Ok((
        int(field(&r.value, "value")?)?,
        int(field(&r.value, "by")?)? as u64,
    ))
}
