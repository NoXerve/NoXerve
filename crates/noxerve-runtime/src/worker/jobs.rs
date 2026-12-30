//! The jobs of a worker whose functions are Rust code. Each call and
//! invocation runs in its own task.

use super::*;
use crate::pedigree::Pedigree;
use crate::serve::Told;

/// A call or an invocation that the worker starts.
struct Run {
    /// The function or callable.
    f: Function,
    /// What it is called with.
    request: Request,
    /// Its request id, root and mark: the calls it makes are its children.
    pedigree: Option<Pedigree>,
    /// How the worker and the caller tell each other when it starts, for
    /// a call that waits to be told.
    told: Option<Told>,
    /// Where the answer goes.
    reply: oneshot::Sender<Answer>,
}

impl Run {
    /// Runs it in a task of its own.
    fn spawn(self) {
        let driver = self.request.worker.mesh().driver.clone();
        driver.spawn(async move {
            // A Rust worker has no limit to refuse a call at, so it is
            // admitted at once, and starts when its caller says so.
            if let Some(told) = self.told
                && !told.admit().await
            {
                return;
            }
            // The calls the function makes are children of this one.
            let (f, request) = (self.f, self.request);
            let answer: Answer = match self.pedigree {
                Some(p) => crate::pedigree::CURRENT.scope(p, f(request)).await,
                None => f(request).await,
            }
            .map(Reply::into_answer)
            .map_err(Failure::of_run);
            let _ = self.reply.send(answer);
        });
    }
}

/// Runs the worker's jobs until it stops.
pub(super) async fn run_native(
    worker: Worker,
    functions: Functions,
    mut inbox: mpsc::UnboundedReceiver<Job>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut counts: BTreeMap<u64, i64> = BTreeMap::new();
    let request = |args, handles: Vec<Handle>, local, caller| Request {
        worker: worker.clone(),
        args,
        callables: handles.into_iter().map(Callable).collect(),
        local,
        caller,
    };
    loop {
        let job = tokio::select! {
            biased;
            _ = &mut stopped => break,
            job = inbox.recv() => match job {
                Some(job) => job,
                None => break,
            },
        };
        let run = match job {
            Job::Call {
                function,
                args,
                handles,
                local,
                caller,
                pedigree,
                reply,
                told,
                ..
            } => match functions.map.get(&function) {
                Some((_, _, f)) => Run {
                    f: f.clone(),
                    request: request(args, handles, local, caller),
                    pedigree,
                    told,
                    reply,
                },
                None => {
                    let _ = reply.send(Err(Failure::new(
                        FailureKind::NotFound,
                        format!("no function {function}"),
                    )));
                    continue;
                }
            },
            Job::Invoke {
                local_id,
                args,
                handles,
                pedigree,
                reads,
                reply,
                ..
            } => {
                // A callable of Rust code has no law of its own, so its id
                // says that it may change something, and a call that reads
                // invokes none.
                if let Some(refused) = crate::callables::law_refusal(reads, local_id) {
                    let _ = reply.send(Err(refused));
                    continue;
                }
                let f = worker
                    .inner
                    .native
                    .lock()
                    .expect("native lock")
                    .get(&local_id)
                    .cloned();
                match f {
                    Some(f) => Run {
                        f,
                        request: request(vec![args], handles, None, None),
                        pedigree: Some(pedigree),
                        told: None,
                        reply,
                    },
                    None => {
                        let _ = reply.send(Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no callable {local_id}"),
                        )));
                        continue;
                    }
                }
            }
            Job::Count(local_id, delta) => {
                let count = counts.entry(local_id).or_default();
                *count += i64::from(delta);
                if *count <= 0 {
                    counts.remove(&local_id);
                    // Dropped with the lock released: what the function
                    // keeps may take locks as it goes.
                    let gone = (worker.inner.native.lock())
                        .expect("native lock")
                        .remove(&local_id);
                    drop(gone);
                }
                continue;
            }
            Job::Closed(_) => continue,
        };
        run.spawn();
    }
}
