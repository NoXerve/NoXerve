//! Many calls at once in a worker's one instance.
//!
//! A worker serves its jobs in one loop on its store ([`Hosted::serve`]).
//! Each call or invocation is a task of the component model. A task that
//! waits, on a call of its own or on any import that gives up the store,
//! leaves the instance to the others. The component model does not tell
//! an import which call it runs for, so the task-group hook tells the host
//! which group of tasks runs ([`Hook`]). The host keeps each group's
//! context ([`Groups`]): its caller, pedigree and deadline, and how many
//! times it sent each of its calls.
//!
//! A worker runs at most [`TASK_SLOTS`] calls at once. Its links never
//! stop reading. A call over the limit waits, admitted and unstarted, in a
//! queue of at most [`WAITING`] calls. It counts as load wherever it was
//! sent from, and it ends by its own deadline. Some calls take no slot:
//!
//! - a call whose call tree already runs a task here, so a chain that
//!   comes back to its worker (A.f → B.g → A.h) never waits on itself;
//! - a call the worker makes to itself, in place, which belongs to the
//!   tree of the call that made it.
//!
//! When the queue is full, a new call is refused at once ([`refused`]).
//! The refusal is counted (`Mesh::refusals`) and never
//! dropped silently. The call never started, so its caller's NoXerve may
//! send it to another worker if the callee's law allows.

use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use noxerve_datatype::Value;
use noxerve_replication::effect::{RequestId, Root};
use tokio::sync::{mpsc, oneshot};
use wasmtime::component::{Accessor, TaskGroupHook, TaskGroupId};

use super::calls::{CALLABLES, Exports};
use super::{HostError, Hosted, SESSION, Work, WorkerState};
use crate::driver::{BoxFuture, Deadline, Driver};
use crate::mesh::Answer;
use crate::pedigree::Pedigree;
use crate::serve::Job;
use crate::wire::{DROP_SESSION, Failure, FailureKind};

/// How many calls a worker runs at once, besides those of call trees it
/// already runs. A waiting task keeps its state in the instance, so this
/// bounds the instance's memory as much as its time.
pub(crate) const TASK_SLOTS: usize = 64;

/// How many admitted calls wait for a slot, at most: as many as run.
pub(crate) const WAITING: usize = TASK_SLOTS;

/// How the `unavailable` failure begins that refuses a call at a worker
/// whose slots and queue are full. The call never started. A component
/// sees it as `failure.refused`.
pub(crate) const REFUSED: &str = "refused:";

/// The refusal of a call at a worker at its limit.
pub(crate) fn refused() -> Failure {
    Failure::new(
        FailureKind::Unavailable,
        format!("{REFUSED} worker at its limit"),
    )
}

/// What a call runs for: what the calls it makes inherit.
#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    /// Who made it, as its credential says.
    pub(crate) caller: Option<Arc<crate::credentials::Caller>>,
    /// Its request id, root and mark: the calls it makes are its children.
    pub(crate) pedigree: Option<Pedigree>,
    /// When its caller stops waiting: the calls it makes end by it.
    pub(crate) deadline: Option<Deadline>,
}

/// A running call's context, and how many times it sent each of its
/// calls: a call sent again is its next attempt.
#[derive(Default)]
struct Running {
    context: Context,
    attempts: BTreeMap<RequestId, u32>,
}

/// The context of each group of tasks, and which group runs now.
#[derive(Default)]
pub(crate) struct Groups {
    current: Option<TaskGroupId>,
    of: BTreeMap<TaskGroupId, Running>,
    /// The context of what runs outside a job, such as `lifecycle.start`.
    outside: Running,
}

impl Groups {
    fn running(&mut self) -> &mut Running {
        let current = self.current;
        match current.and_then(|g| self.of.get_mut(&g)) {
            Some(running) => running,
            None => &mut self.outside,
        }
    }
}

/// Tells [`Groups`] which group of tasks runs, and when one is gone.
pub(crate) struct Hook(pub(crate) Arc<Mutex<Groups>>);

impl TaskGroupHook for Hook {
    fn handle_start(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle_enter(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        self.0.lock().expect("groups lock").current = Some(id);
        Ok(())
    }

    fn handle_exit(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        self.0.lock().expect("groups lock").current = None;
        Ok(())
    }

    fn handle_finish(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        self.0.lock().expect("groups lock").of.remove(&id);
        Ok(())
    }
}

impl WorkerState {
    /// The context of the call the component runs now.
    pub(super) fn context(&self) -> Context {
        let mut groups = self.groups.lock().expect("groups lock");
        groups.running().context.clone()
    }

    /// The attempt that sending `request` now is, counting the times the
    /// component sent it while running this call.
    pub(super) fn attempt(&self, request: RequestId) -> u32 {
        let mut groups = self.groups.lock().expect("groups lock");
        let n = groups.running().attempts.entry(request).or_insert(0);
        let attempt = *n;
        *n += 1;
        attempt
    }

    /// Gives the call that `group` started the context it runs for.
    pub(super) fn enter(&self, group: TaskGroupId, context: Context) {
        let running = Running {
            context,
            attempts: BTreeMap::new(),
        };
        let mut groups = self.groups.lock().expect("groups lock");
        groups.of.insert(group, running);
    }

    /// Sets the context of what runs outside a job.
    #[cfg(test)]
    pub(super) fn set_outside(&self, context: Context) {
        let mut groups = self.groups.lock().expect("groups lock");
        groups.outside = Running {
            context,
            attempts: BTreeMap::new(),
        };
    }
}

/// What a running piece of work holds.
#[derive(Clone, Copy, Default)]
struct Held {
    /// The root of its call tree.
    root: Option<Root>,
    /// Whether it takes one of the [`TASK_SLOTS`].
    slot: bool,
    /// Whether it tells the component news of a hold: one at a time, in
    /// order.
    news: bool,
}

/// A piece of work that ended.
struct Ended {
    held: Held,
    outcome: Result<(), HostError>,
}

/// The slots taken, the call trees that run here, and whether news of a
/// hold is being told.
#[derive(Default)]
struct Slots {
    taken: usize,
    trees: BTreeMap<Root, usize>,
    telling: bool,
}

impl Slots {
    /// What `job` holds if it may start now: always, unless it needs a
    /// slot and none is free.
    fn admit(&self, job: &Job) -> Option<Held> {
        let root = root_of(job);
        let chained = root.is_some_and(|r| self.trees.contains_key(&r));
        if chained || !needs_slot(job) {
            return Some(Held {
                root,
                ..Held::default()
            });
        }
        (self.taken < TASK_SLOTS).then_some(Held {
            root,
            slot: true,
            news: false,
        })
    }

    fn start(&mut self, held: Held) {
        self.taken += usize::from(held.slot);
        self.telling |= held.news;
        if let Some(root) = held.root {
            *self.trees.entry(root).or_default() += 1;
        }
    }

    fn end(&mut self, held: Held) {
        self.taken -= usize::from(held.slot);
        self.telling &= !held.news;
        if let Some(root) = held.root {
            match self.trees.get_mut(&root) {
                Some(n) if *n > 1 => *n -= 1,
                _ => {
                    self.trees.remove(&root);
                }
            }
        }
    }
}

/// The root of the call tree a job belongs to.
fn root_of(job: &Job) -> Option<Root> {
    match job {
        Job::Call { pedigree, .. } => pedigree.map(|p| p.root),
        Job::Invoke { pedigree, .. } => Some(pedigree.root),
        Job::Count(..) | Job::Closed(_) => None,
    }
}

/// Calls and invocations take slots. Closing a session and keeping count
/// of references are the worker's own bookkeeping, and run at once.
fn needs_slot(job: &Job) -> bool {
    match job {
        Job::Call { function, .. } => function != DROP_SESSION,
        Job::Invoke { .. } => true,
        Job::Count(..) | Job::Closed(_) => false,
    }
}

/// Whether nobody waits for `job` any more: its caller gave up, or its
/// deadline passed.
fn gone(job: &Job, driver: &Driver) -> bool {
    match job {
        Job::Call {
            reply, deadline, ..
        }
        | Job::Invoke {
            reply, deadline, ..
        } => reply.is_closed() || driver.passed(*deadline),
        Job::Count(..) | Job::Closed(_) => false,
    }
}

/// Answers `job` with `failure`, if it waits for an answer.
fn answer(job: Job, failure: Failure) {
    if let Job::Call { reply, .. } | Job::Invoke { reply, .. } = job {
        let _ = reply.send(Err(failure));
    }
}

/// Ends the waiting calls whose deadline passed or whose caller gave up.
fn prune(waiting: &mut VecDeque<Job>, driver: &Driver) {
    if !waiting.iter().any(|job| gone(job, driver)) {
        return;
    }
    let mut kept = VecDeque::with_capacity(waiting.len());
    for job in waiting.drain(..) {
        if gone(&job, driver) {
            let late = Failure::new(
                FailureKind::Timeout,
                "the deadline passed while the call waited for a slot",
            );
            answer(job, late);
        } else {
            kept.push_back(job);
        }
    }
    *waiting = kept;
}

/// The next of `tasks` that ends.
async fn ends(tasks: &mut Vec<BoxFuture<'_, Ended>>) -> Ended {
    poll_fn(|cx| {
        let mut all = tasks.iter_mut().enumerate();
        let ended = all.find_map(|(i, t)| match t.as_mut().poll(cx) {
            Poll::Ready(got) => Some((i, got)),
            Poll::Pending => None,
        });
        match ended {
            Some((i, got)) => {
                drop(tasks.swap_remove(i));
                Poll::Ready(got)
            }
            None => Poll::Pending,
        }
    })
    .await
}

/// The next job: those set aside first, then the mesh's.
async fn next_job(
    backlog: &mut VecDeque<Job>,
    inbox: &mut mpsc::UnboundedReceiver<Job>,
) -> Option<Job> {
    match backlog.pop_front() {
        Some(job) => Some(job),
        None => inbox.recv().await,
    }
}

/// A piece of work as a task of the serving loop.
fn task<'a>(
    exports: Exports<'a>,
    acc: &'a Accessor<WorkerState>,
    held: Held,
    work: Work,
) -> BoxFuture<'a, Ended> {
    Box::pin(async move {
        let outcome = exports.work(acc, work).await;
        Ended { held, outcome }
    })
}

/// What the serving loop does next.
enum Step {
    Stop,
    Closed,
    Ended(Ended),
    Work(Work),
}

impl Hosted {
    /// Serves the worker's jobs, many at once, until `stopped` fires, or
    /// until the mesh gives no more and the last call ends. A failure of
    /// one piece of work goes to `fault`; the others go on.
    pub(crate) async fn serve(
        &mut self,
        stopped: &mut oneshot::Receiver<()>,
        fault: &(dyn Fn(HostError) + Send + Sync),
    ) -> Result<(), HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
        };
        let inbox = &mut self.inbox;
        let backlog = &mut self.backlog;
        let hold_news = &mut self.hold_news;
        let mesh = &self.mesh;
        self.store
            .run_concurrent(async move |acc| {
                let driver = &mesh.driver;
                let mut slots = Slots::default();
                let mut waiting: VecDeque<Job> = VecDeque::new();
                let mut news: VecDeque<super::holds::HoldNews> = VecDeque::new();
                let mut tasks: Vec<BoxFuture<'_, Ended>> = Vec::new();
                let mut open = true;
                loop {
                    // Waiting calls start as slots free, in the order they
                    // came; a call of a tree that runs here starts at once.
                    prune(&mut waiting, driver);
                    let mut i = 0;
                    while i < waiting.len() {
                        match slots.admit(&waiting[i]) {
                            Some(held) => {
                                let job = waiting.remove(i).expect("a waiting call");
                                slots.start(held);
                                tasks.push(task(exports, acc, held, Work::Job(job)));
                            }
                            None => i += 1,
                        }
                    }
                    if !slots.telling
                        && let Some(next) = news.pop_front()
                    {
                        let held = Held {
                            news: true,
                            ..Held::default()
                        };
                        slots.start(held);
                        tasks.push(task(exports, acc, held, Work::Hold(next)));
                    }
                    if !open && tasks.is_empty() {
                        break;
                    }
                    let step = tokio::select! {
                        biased;
                        _ = &mut *stopped => Step::Stop,
                        ended = ends(&mut tasks), if !tasks.is_empty() => Step::Ended(ended),
                        Some(told) = hold_news.recv() => Step::Work(Work::Hold(told)),
                        job = next_job(backlog, inbox), if open => match job {
                            Some(job) => Step::Work(Work::Job(job)),
                            None => Step::Closed,
                        },
                    };
                    match step {
                        Step::Stop => break,
                        Step::Closed => open = false,
                        Step::Ended(ended) => {
                            slots.end(ended.held);
                            if let Err(e) = ended.outcome {
                                fault(e);
                            }
                        }
                        Step::Work(Work::Hold(told)) => news.push_back(told),
                        Step::Work(Work::Job(job)) => match slots.admit(&job) {
                            Some(held) => {
                                slots.start(held);
                                tasks.push(task(exports, acc, held, Work::Job(job)));
                            }
                            None => {
                                prune(&mut waiting, driver);
                                if waiting.len() < WAITING {
                                    waiting.push_back(job);
                                } else {
                                    mesh.count_refusal();
                                    answer(job, refused());
                                }
                            }
                        },
                    }
                }
            })
            .await?;
        Ok(())
    }

    /// Does one piece of work, alone.
    #[cfg(test)]
    pub(super) async fn one(&mut self, work: Work) -> Result<(), HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
        };
        self.store
            .run_concurrent(async move |acc| exports.work(acc, work).await)
            .await?
    }
}

impl Exports<'_> {
    /// Does one piece of work: a job from the mesh, or news of a hold.
    /// Errors of a call go back to its caller; only a failure of the
    /// worker itself is returned.
    pub(super) async fn work(
        self,
        acc: &Accessor<WorkerState>,
        work: Work,
    ) -> Result<(), HostError> {
        let job = match work {
            Work::Hold(news) => return self.tell(acc, news).await,
            Work::Job(job) => job,
        };
        match job {
            Job::Call {
                function,
                args,
                sessions,
                reply,
                ..
            } if function == DROP_SESSION => {
                let answer = self.drop_session(acc, &args, sessions).await;
                let _ = reply.send(answer);
            }
            Job::Call {
                function,
                args,
                handles,
                sessions,
                caller,
                pedigree,
                deadline,
                reply,
                ..
            } => {
                let context = Context {
                    caller,
                    pedigree,
                    deadline: Some(deadline),
                };
                let called = self
                    .call(acc, &function, args, handles, sessions, context)
                    .await;
                let answer = match called {
                    Ok(r) => Ok((r.value, r.callables)),
                    Err(e) => Err(e.failure()),
                };
                let _ = reply.send(answer);
            }
            Job::Invoke {
                local_id,
                args,
                handles,
                pedigree,
                deadline,
                reply,
            } => {
                let context = Context {
                    caller: None,
                    pedigree: Some(pedigree),
                    deadline: Some(deadline),
                };
                let answer = match self.invoke(acc, local_id, &args, handles, context).await {
                    Ok(Ok(r)) => Ok((r.value, r.callables)),
                    Ok(Err(e)) => Err(e.into()),
                    Err(e) => Err(e.failure()),
                };
                let _ = reply.send(answer);
            }
            Job::Count(local_id, delta) => self.count(acc, local_id, delta).await?,
            Job::Closed(link) => {
                let sessions = acc.with(|mut a| a.get().sessions.remove(&link));
                for (_, session) in sessions.unwrap_or_default() {
                    session.resource_drop_concurrent(acc).await?;
                }
            }
        }
        Ok(())
    }

    /// Closes the session that `args` names, `session:<n>`, on the client
    /// connection `sessions`: its holder dropped it.
    async fn drop_session(
        self,
        acc: &Accessor<WorkerState>,
        args: &[Value],
        sessions: Option<u64>,
    ) -> Answer {
        let not_found =
            || Failure::new(FailureKind::NotFound, "no such session on this connection");
        let [Value::Text(text)] = args else {
            return Err(Failure::new(
                FailureKind::Invalid,
                format!("{DROP_SESSION} takes one session, `{SESSION}<n>`"),
            ));
        };
        let n: u64 = text
            .strip_prefix(SESSION)
            .and_then(|n| n.parse().ok())
            .ok_or_else(not_found)?;
        let session = acc
            .with(|mut a| {
                let state = a.get();
                state.sessions.get_mut(&sessions?)?.remove(&n)
            })
            .ok_or_else(not_found)?;
        session
            .resource_drop_concurrent(acc)
            .await
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?;
        Ok((Value::Null, Vec::new()))
    }

    /// Counts a reference the runtime library took (`+1`) or gave back
    /// (`-1`) to the callable `local_id`; once none is left, the worker's
    /// `callables.drop` frees it.
    async fn count(
        self,
        acc: &Accessor<WorkerState>,
        local_id: u64,
        delta: i32,
    ) -> Result<(), HostError> {
        let gone = acc.with(|mut a| {
            let counts = &mut a.get().counts;
            let count = counts.entry(local_id).or_default();
            *count += i64::from(delta);
            let gone = *count <= 0;
            if gone {
                counts.remove(&local_id);
            }
            gone
        });
        if gone {
            let free = acc.with(|mut a| self.typed::<(u64,), ()>(&mut a, CALLABLES, "drop"))?;
            free.call_concurrent(acc, (local_id,)).await?;
        }
        Ok(())
    }
}
