//! # 14. Session stickiness
//!
//! **Problem.** A client's calls should go to one worker, which keeps the
//! client's session in memory: a shopping cart, a game, an editor. When
//! that worker dies, the client goes on with another one, without losing
//! what the session saved.
//!
//! **Property.** While the session's worker lives, every call of the
//! session runs on it. When it dies, the client's calls fail rather than
//! run elsewhere with an empty session; reopened, the session goes on from
//! its last saved state.
//!
//! **Solution.** A session is a callable. `sess.open` is called with the
//! client's id as its key, so placement picks the worker; that worker
//! makes a callable holding the session, and the client calls it. A
//! callable always runs on the worker that made it, so stickiness is not a
//! routing preference but a property of the value. The session saves its
//! state to a `map` under the client's id, and a new session starts from
//! it.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use noxerve_runtime::{Failure, Functions, Reply, Value, Worker, WorkerBuilder};

use crate::values::{int, int_of, record};

/// The map the sessions save their state in.
pub const SAVED: &str = "sessions";

/// Declares the map and `sess.open`.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(SAVED).functions(
        // Opening makes a new session each time: once.
        Functions::new().add("sess.open", |req| async move {
            let client = req.text(0)?.to_string();
            let session = open(&req.worker, &client).await?;
            Ok(Reply::callable(session))
        }),
    )
}

/// Opens `client`'s session on `worker`, from its saved state.
pub async fn open(worker: &Worker, client: &str) -> Result<noxerve_runtime::Callable, Failure> {
    let saved = worker.map(SAVED)?;
    let count = int_of(saved.get(client.as_bytes()).await?)?.unwrap_or(0);
    let count = Arc::new(AtomicI64::new(count));
    let client = client.to_string();
    worker.callable(move |req| {
        let (count, client) = (count.clone(), client.clone());
        async move {
            // One call of the session: add to its count, save the count,
            // and say where it ran. A callable states no law, so the
            // runtime library never sends an invocation twice.
            let add = int(req.arg(0)?)?;
            let n = count.fetch_add(add, Ordering::SeqCst) + add;
            req.worker
                .map(SAVED)?
                .put(client.as_bytes(), &Value::Int(n), vec![])
                .await?;
            Ok(Reply::new(record([
                ("count", Value::Int(n)),
                ("by", Value::Int(req.worker.id() as i64)),
            ])))
        }
    })
}
