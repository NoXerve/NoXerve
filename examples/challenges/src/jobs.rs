//! # 5. Work distribution, each job done once in effect
//!
//! **Problem.** Clients submit jobs through any worker; the workers share
//! them out and do each one. A worker may crash in the middle of a job,
//! and two workers may briefly disagree on who should do it.
//!
//! **Property.** Every submitted job is done, and its effect is taken
//! exactly once by the sink it writes to, whatever crashes, partitions or
//! repeated attempts happen.
//!
//! **Solution.** No dispatcher and no queue.
//!
//! - **The state carries the fact.** Submitting a job writes it to a `map`
//!   (`job/<id>`); finishing it writes `done/<id>`. A call only wakes the
//!   worker that should look.
//! - **Placement decides who.** The worker that placement ranks first for
//!   the job's id does it. Every worker computes the same answer from its
//!   view, so no message is needed; when the view changes, each worker
//!   looks again at the jobs not done.
//! - **The sink takes each effect once.** Two workers can do one job, while
//!   their views differ or when one crashed after the effect and before
//!   `done/<id>`. The effect carries the job's id, its effect key, and the
//!   sink takes each key once: an idempotent consumer.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use noxerve_runtime::watch::Change;
use noxerve_runtime::{Event, Failure, Functions, Law, Reply, Value, Worker, WorkerBuilder};
use tokio::sync::Notify;

/// The map that holds jobs and what is done.
pub const JOBS: &str = "jobs";

/// Declares the map and the wake-up function.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(JOBS).functions(
        // Waking a worker twice is harmless: idempotent.
        Functions::new().add_with("jobs.wake", Law::Idempotent, |_req| async {
            Ok(Reply::new(Value::Null))
        }),
    )
}

/// A sink outside the group that takes each job's effect once.
#[derive(Debug, Default)]
pub struct Sink {
    /// Each job's effect, by job id: the worker that did it.
    pub taken: BTreeMap<String, u64>,
    /// Effects offered again for a job already taken, and refused.
    pub repeats: usize,
    /// Wakes whoever waits on an effect offered.
    pub news: Arc<Notify>,
}

impl Sink {
    /// Takes the effect of job `id` by `worker`, unless it took one before.
    pub fn take(&mut self, id: &str, worker: u64) {
        if self.taken.contains_key(id) {
            self.repeats += 1;
        } else {
            self.taken.insert(id.to_string(), worker);
        }
        self.news.notify_waiters();
    }
}

/// Submits job `id` through `worker`: records it, then wakes the worker
/// that should do it. The job is done even if the wake-up is lost.
pub async fn submit(worker: &Worker, id: &str) -> Result<(), Failure> {
    let jobs = worker.map(JOBS)?;
    jobs.put(format!("job/{id}").as_bytes(), &Value::Null, vec![])
        .await?;
    let _ = worker
        .call_key(id.as_bytes(), "jobs.wake", vec![], vec![])
        .await;
    Ok(())
}

/// Runs the jobs `worker` is responsible for, now and as jobs and views
/// change, with effects into `sink`, until the worker stops.
pub fn run(worker: Worker, sink: Arc<Mutex<Sink>>) -> Result<tokio::task::JoinHandle<()>, Failure> {
    let jobs = worker.map(JOBS)?;
    let mut watch = jobs.watch(b"", None)?;
    let mut events = worker.events();
    Ok(tokio::spawn(async move {
        let mut todo = BTreeSet::new();
        let mut done = BTreeSet::new();
        loop {
            tokio::select! {
                batch = watch.next() => {
                    let Some(batch) = batch else { return };
                    for change in batch.changes {
                        let Change::Put { key, .. } = change else { continue };
                        let key = String::from_utf8_lossy(&key).into_owned();
                        if let Some(id) = key.strip_prefix("job/") {
                            todo.insert(id.to_string());
                        } else if let Some(id) = key.strip_prefix("done/") {
                            done.insert(id.to_string());
                        }
                    }
                }
                event = events.recv() => match event {
                    Ok(Event::ViewChanged(_)) => {}
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                },
            }
            todo.retain(|id| !done.contains(id));
            for id in todo.clone() {
                if worker.place(id.as_bytes(), 1).first() != Some(&worker.id()) {
                    continue;
                }
                // The job's effect, keyed by the job, then the fact.
                sink.lock().expect("sink lock").take(&id, worker.id());
                let _ = jobs
                    .put(format!("done/{id}").as_bytes(), &Value::Null, vec![])
                    .await;
                done.insert(id.clone());
                todo.remove(&id);
            }
        }
    }))
}
