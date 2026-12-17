//! # 2. Replicated key-value store
//!
//! **Problem.** Clients read, write and compare-and-set keys through any
//! worker. Workers crash and restart, and links drop.
//!
//! **Property.** Linearizability, per key: every history of reads, writes
//! and compare-and-sets is equivalent to one in which each operation takes
//! effect at one instant between its call and its return. An operation
//! that failed may or may not have taken effect. Two compare-and-sets from
//! one value never both succeed.
//!
//! **Solution.** A declared `register`, behind three functions with their
//! laws: `kv.get` is read-only; `kv.put` is once, with the write's id as its
//! effect key; and `kv.cas` is once. The runtime library may retry the
//! first two on another worker: a read changes nothing, and the callee's
//! runtime library takes each write id once across its workers, so a copy
//! of a write never runs after a later write. It never retries the third.
//! A client calls any worker; the runtime library picks it.

use noxerve_runtime::{
    Failure, FailureKind, Functions, Law, Reply, Swap, Value, Worker, WorkerBuilder,
};

use crate::values::{int, int_of};

/// The register.
pub const KV: &str = "kv";

/// Declares the register and the functions.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.register(KV).functions(functions())
}

fn functions() -> Functions {
    Functions::new()
        .add_with("kv.get", Law::ReadOnly, |req| async move {
            let key = req.text(0)?;
            let value = req.worker.register(KV)?.get(key.as_bytes()).await?;
            Ok(value.unwrap_or_else(|| Reply::new(Value::Null)))
        })
        // A write is not idempotent: a copy that runs after another write
        // would bring its value back. So it is once, keyed by the write's
        // id (parameter 2): every copy of one write takes the same id, and
        // only the first copy to claim it runs.
        .add_keyed("kv.put", 2, |req| async move {
            let (key, value) = (req.text(0)?, req.arg(1)?);
            req.worker
                .register(KV)?
                .put(key.as_bytes(), value, vec![])
                .await?;
            Ok(Reply::new(Value::Null))
        })
        .add_with("kv.cas", Law::Once, |req| async move {
            let (key, expect, new) = (req.text(0)?, req.arg(1)?, req.arg(2)?);
            let expect = (*expect != Value::Null).then_some(expect);
            let swap = req
                .worker
                .register(KV)?
                .compare_and_set(key.as_bytes(), expect, Some(new), vec![])
                .await?;
            Ok(Reply::new(match swap {
                Swap::Done => Value::Bool(true),
                Swap::Found(_) => Value::Bool(false),
            }))
        })
}

/// A client of the store, through `worker`; any worker answers.
pub struct Client<'a> {
    /// The worker it calls through.
    pub worker: &'a Worker,
}

impl Client<'_> {
    /// The value of `key`.
    pub async fn get(&self, key: &str) -> Result<Option<i64>, Failure> {
        let r = self
            .worker
            .call_any("kv.get", vec![Value::Text(key.into())], vec![])
            .await?;
        match r.value {
            Value::Null => Ok(None),
            v => int(&v).map(Some),
        }
    }

    /// Writes `value` to `key`, as the write `write`: an id the client
    /// gives no other write.
    pub async fn put(&self, key: &str, value: i64, write: &str) -> Result<(), Failure> {
        self.worker
            .call_any(
                "kv.put",
                vec![
                    Value::Text(key.into()),
                    Value::Int(value),
                    Value::Text(write.into()),
                ],
                vec![],
            )
            .await
            .map(drop)
    }

    /// Writes `new` to `key` if it holds `expect`; whether it did.
    pub async fn cas(&self, key: &str, expect: Option<i64>, new: i64) -> Result<bool, Failure> {
        let expect = expect.map_or(Value::Null, Value::Int);
        let r = self
            .worker
            .call_any(
                "kv.cas",
                vec![Value::Text(key.into()), expect, Value::Int(new)],
                vec![],
            )
            .await?;
        match r.value {
            Value::Bool(b) => Ok(b),
            other => Err(Failure::new(FailureKind::Invalid, format!("{other:?}"))),
        }
    }
}

/// Reads `key` straight from this worker's register handle.
pub async fn get_local(worker: &Worker, key: &str) -> Result<Option<i64>, Failure> {
    int_of(worker.register(KV)?.get(key.as_bytes()).await?)
}
