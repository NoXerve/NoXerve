//! Many calls at once in a worker's one instance.
//!
//! A worker serves its jobs in one loop on its store ([`Hosted::serve`]).
//! Each call or invocation is a task of the component model. A task that
//! waits, on a call of its own or on any import that gives up the store,
//! leaves the instance to the others. The component model does not tell
//! an import which call it runs for, so the task-group hook tells the host
//! which group of tasks runs ([`Hook`]). For each group the host keeps the
//! caller, pedigree, deadline and path of the call it runs ([`Groups`]),
//! and how many times the call sent each of its own calls.
//!
//! A worker runs at most [`TASK_SLOTS`] calls at once. Its links never
//! stop reading. A call over the limit waits, admitted and unstarted, in a
//! queue of at most [`WAITING`] calls. It counts as load wherever it was
//! sent from, and it ends by its own deadline. Two kinds of call take no
//! slot. One is a call whose call tree already runs a task here, so that a
//! chain that comes back to its worker (A.f → B.g → A.h) never waits on
//! itself. The other is a call the worker makes to itself, in place, which
//! belongs to the tree of the call that made it.
//!
//! Every call the worker runs, and every call it makes and waits on, also
//! takes a share of the worker's budget ([`crate::budget`]), in place or
//! not. A call refused for want of a slot, a place in the queue or a share
//! is refused at once ([`refused`]). The refusal is counted and never
//! dropped silently. The call never started, so its caller's NoXerve sends
//! it to another worker, whatever the callee's law. A call with an effect
//! key waits, admitted, until its caller has claimed the key, and tells it
//! so right before it would start, past every limit that could refuse it
//! ([`crate::serve::Told`]).
//!
//! A call in place that would come back to a function still waiting on
//! its chain in this worker is refused with a cycle, and so is a chain of
//! calls in place deeper than [`DEPTH`](path::DEPTH). When a running call's deadline
//! passes or its caller stops waiting, the host answers for it at once and
//! cancels it ([`Cancel`]). The host cannot stop a guest task, so the
//! task's own waits on the host end, with `cancelled`, and the task ends
//! at its next wait. Then the slot and share it held are free again. At
//! API level 2, one that reaches no wait ends its instance once its
//! deadline has passed ([`TICKS_TO_END`]).

use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use noxerve_datatype::Value;
use noxerve_replication::effect::Root;
use tokio::sync::{mpsc, oneshot, watch};
use wasmtime::component::{Accessor, ResourceAny};

use super::calls::Exports;
use super::{CallError, CallFailure, HostError, Hosted, SESSION, Work, WorkerState};
use crate::budget::{Budget, Permit};
use crate::driver::{BoxFuture, Deadline, Driver};
use crate::mesh::Answer;
use crate::serve::Job;
use crate::wire::{DROP_SESSION, Failure, FailureKind};

/// How many calls a worker runs at once, besides those of call trees it
/// already runs. A waiting task keeps its state in the instance, so this
/// bounds the instance's memory as much as its time.
pub(crate) const TASK_SLOTS: usize = 64;

/// How many admitted calls wait for a slot, at most, which is as many as
/// run.
pub(crate) const WAITING: usize = TASK_SLOTS;

/// The CPU bound of API level 2: how many epoch ticks a task may run, in
/// all, once its call's deadline has passed or its worker is told to
/// stop. Its waits on the host end at once then, so a task that reaches
/// one ends there. One that reaches none blocks every task of its
/// instance, and the host cannot end one task, so past these ticks the
/// instance ends, with every call on it. Those callers hear
/// `unavailable`, and may send again as their laws allow. The worker
/// makes a new instance in its place each time, and stays in its group
/// with its holds; only a new instance that cannot start takes it out
/// (`renew`). A caller that goes away counts no tick: the waits of its
/// call end, and its deadline still bounds it.
pub(crate) const TICKS_TO_END: u32 = 10;

/// The exports whose `start` and `stop` begin and end a worker. Level 2's
/// `start` is async; level 1's is not.
const LIFECYCLES: [&str; 2] = [
    "noxerve:platform/lifecycle@1.2.0",
    "noxerve:platform/lifecycle@0.1.0",
];

/// The function name of `lifecycle.start`, as a call's path writes it.
const START: &str = "lifecycle.start";

/// The refusal of a call at a worker at its limit.
pub(crate) fn refused() -> Failure {
    Failure::refused("worker at its limit")
}

mod groups;
mod path;

pub(crate) use path::with_path;
pub(crate) use path::{chain, in_place_path, invocation};

pub(crate) use groups::{Cancel, Context, Groups, Hook, Lends, Lent, Stuck};

/// What a running piece of work holds.
#[derive(Clone, Copy, Default)]
struct Held {
    /// The root of its call tree.
    root: Option<Root>,
    /// Whether it takes one of the [`TASK_SLOTS`].
    slot: bool,
    /// Whether it tells the component news of a hold, which goes one at a
    /// time, in order.
    news: bool,
}

/// A piece of work that ended.
struct Ended {
    held: Held,
    outcome: Result<(), HostError>,
    /// Whether it was `lifecycle.start`.
    start: bool,
    /// What `lifecycle.start` gave, if it gave anything.
    started: Option<Result<(), Failure>>,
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
    /// What `job` holds if it may start now. It may, unless it needs a
    /// slot and none is free. While `lifecycle.start` runs (`only`), only
    /// calls of its tree start.
    fn admit(&self, job: &Job, only: Option<Root>) -> Option<Held> {
        let root = root_of(job);
        if only.is_some_and(|only| root != Some(only)) {
            return None;
        }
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

/// The refusal of a call or an invocation that would come back to a
/// function or a callable on the path of the chain in place that made it,
/// or make that chain deeper than [`DEPTH`](path::DEPTH). An invocation is
/// a step of the chain as a call is, so a chain that goes through
/// callables is bounded as one of calls is.
pub(crate) fn refusal(job: &Job) -> Option<Failure> {
    match job {
        Job::Call { function, path, .. } => chain(path, function).err(),
        Job::Invoke { local_id, path, .. } => chain(path, &invocation(*local_id)).err(),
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

/// Whether a job is a call or an invocation, which takes a share of the
/// budget.
fn is_call(job: &Job) -> bool {
    matches!(job, Job::Call { .. } | Job::Invoke { .. }) && needs_slot(job)
}

/// Whether nobody waits for `job` any more, because its caller gave up or
/// its deadline passed.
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

/// When `job`'s caller stops waiting for it, if it waits for an answer.
fn deadline_of(job: &Job) -> Option<Deadline> {
    match job {
        Job::Call { deadline, .. } | Job::Invoke { deadline, .. } => Some(*deadline),
        Job::Count(..) | Job::Closed(_) => None,
    }
}

/// Waits until `deadline`, or for ever without one.
async fn until(driver: &Arc<Driver>, deadline: Option<Deadline>) {
    match deadline {
        Some(deadline) => driver.until(deadline).await,
        None => std::future::pending().await,
    }
}

/// Answers `job` with `failure`, if it waits for an answer.
fn answer(job: Job, failure: Failure) {
    if let Job::Call { reply, .. } | Job::Invoke { reply, .. } = job {
        let _ = reply.send(Err(failure));
    }
}

/// The answer of a call whose deadline passed before it started.
fn late() -> Failure {
    Failure::new(
        FailureKind::Timeout,
        "the deadline passed before the call started",
    )
}

/// Ends the waiting calls whose deadline passed or whose caller gave up.
fn prune(waiting: &mut VecDeque<Job>, driver: &Driver) {
    if !waiting.iter().any(|job| gone(job, driver)) {
        return;
    }
    let mut kept = VecDeque::with_capacity(waiting.len());
    for job in waiting.drain(..) {
        if gone(&job, driver) {
            answer(job, late());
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

/// The next job, those set aside first, then the mesh's.
async fn next_job(
    backlog: &mut VecDeque<Job>,
    inbox: &mut mpsc::UnboundedReceiver<Job>,
) -> Option<Job> {
    match backlog.pop_front() {
        Some(job) => Some(job),
        None => inbox.recv().await,
    }
}

/// How a call's task ended.
enum Ran {
    /// The call ran to its end.
    Done(Result<(), HostError>),
    /// Its caller stopped waiting.
    Gone,
    /// Its deadline passed while it ran.
    Late,
}

/// A piece of work as a task of the serving loop. A call or invocation
/// is answered when it ends, or when its deadline passes first. If its
/// deadline passes or its caller stops waiting before it ends, it is
/// cancelled, and the task waits for the component's task to end. Its
/// slot and its share of the budget are given back then.
fn task<'a>(
    exports: Exports<'a>,
    acc: &'a Accessor<WorkerState>,
    driver: &'a Arc<Driver>,
    held: Held,
    work: Work,
    permit: Option<Permit>,
) -> BoxFuture<'a, Ended> {
    Box::pin(async move {
        let outcome = match work {
            Work::Job(mut job) => {
                let (inner, answered) = oneshot::channel();
                let waiting = match &mut job {
                    Job::Call {
                        reply, deadline, ..
                    }
                    | Job::Invoke {
                        reply, deadline, ..
                    } => Some((std::mem::replace(reply, inner), *deadline)),
                    Job::Count(..) | Job::Closed(_) => None,
                };
                let cancel: Cancel = Arc::new(watch::channel(false).0);
                let run = exports.work_in(acc, Work::Job(job), Some(cancel.clone()));
                tokio::pin!(run);
                match waiting {
                    None => run.await,
                    Some((mut reply, deadline)) => {
                        let mut answered = answered;
                        let ran = tokio::select! {
                            biased;
                            outcome = &mut run => Ran::Done(outcome),
                            () = reply.closed() => Ran::Gone,
                            () = driver.until(deadline) => Ran::Late,
                        };
                        match ran {
                            Ran::Done(outcome) => {
                                if let Ok(a) = answered.try_recv() {
                                    let _ = reply.send(a);
                                }
                                outcome
                            }
                            Ran::Gone | Ran::Late => {
                                // The caller hears the answer if the call
                                // gave one before its task ended, or else
                                // the deadline pass; or it has gone.
                                if matches!(ran, Ran::Late) {
                                    let late = || {
                                        Err(Failure::new(
                                            FailureKind::Timeout,
                                            "the deadline passed while the call ran",
                                        ))
                                    };
                                    let _ =
                                        reply.send(answered.try_recv().unwrap_or_else(|_| late()));
                                } else {
                                    drop(reply);
                                }
                                // The component's task runs on to its next
                                // wait on the host, which now ends.
                                cancel.send_replace(true);
                                run.await
                            }
                        }
                    }
                }
            }
            hold => exports.work(acc, hold).await,
        };
        drop(permit);
        // Sessions closed while this call borrowed them go now.
        let swept = exports.sweep(acc).await;
        Ended {
            held,
            outcome: outcome.and(swept),
            start: false,
            started: None,
        }
    })
}

/// `lifecycle.start` as a task of the serving loop.
fn start_task<'a>(
    exports: Exports<'a>,
    acc: &'a Accessor<WorkerState>,
    context: Context,
) -> BoxFuture<'a, Ended> {
    Box::pin(async move {
        acc.with(|mut a| a.get().set_outside(context));
        let started = exports.start(acc).await;
        acc.with(|mut a| a.get().set_outside(Context::default()));
        let (outcome, started) = match started {
            Ok(s) => (Ok(()), Some(s)),
            Err(e) => (Err(e), None),
        };
        Ended {
            held: Held::default(),
            outcome,
            start: true,
            started,
        }
    })
}

/// What the serving loop starts its jobs with.
struct Serving<'a> {
    exports: Exports<'a>,
    acc: &'a Accessor<WorkerState>,
    driver: &'a Arc<Driver>,
    budget: &'a Budget,
    /// While `lifecycle.start` runs, the root of its call tree.
    only: Option<Root>,
}

impl<'a> Serving<'a> {
    /// Starts `job` if it may start now, or else sets it to wait, or
    /// refuses it when the queue or the budget is full.
    fn admit(
        &self,
        job: Job,
        slots: &mut Slots,
        waiting: &mut VecDeque<Job>,
        tasks: &mut Vec<BoxFuture<'a, Ended>>,
    ) {
        if gone(&job, self.driver) {
            answer(job, late());
            return;
        }
        let Some(held) = slots.admit(&job, self.only) else {
            prune(waiting, self.driver);
            // The worker's own bookkeeping waits only while `start` runs,
            // and is never refused.
            if waiting.len() < WAITING || !is_call(&job) {
                waiting.push_back(job);
            } else {
                self.budget.count_refusal();
                answer(job, refused());
            }
            return;
        };
        let permit = if is_call(&job) {
            let Some(permit) = self.budget.take() else {
                self.budget.count_refusal();
                answer(job, refused());
                return;
            };
            Some(permit)
        } else {
            None
        };
        slots.start(held);
        let work = Work::Job(job);
        tasks.push(task(
            self.exports,
            self.acc,
            self.driver,
            held,
            work,
            permit,
        ));
    }
}

/// What the serving loop does next.
enum Step {
    Stop,
    /// The deadline of a waiting call passed.
    Late,
    Closed,
    Ended(Ended),
    Work(Work),
}

impl Hosted {
    /// Serves the worker's jobs, many at once, until `stopped` fires, or
    /// until the mesh gives no more and the last call ends. A failure of
    /// one piece of work goes to `fault`, and the others go on.
    pub(crate) async fn serve(
        &mut self,
        stopped: &mut Option<oneshot::Receiver<()>>,
        fault: &(dyn Fn(HostError) + Send + Sync),
    ) -> Result<(), HostError> {
        self.serving(stopped, None, fault).await?;
        Ok(())
    }

    /// Calls `lifecycle.start`, as the first call of a new call tree, while
    /// the loop serves the calls in place that it makes. Other jobs wait
    /// for [`serve`](Self::serve). The calls `start` makes have no deadline
    /// to inherit, so each states its own.
    ///
    /// Once `stopped` fires, it is taken, `start`'s waits end, and `start`
    /// ends, at its next wait or with its instance ([`TICKS_TO_END`]).
    pub(crate) async fn start(
        &mut self,
        stopped: &mut Option<oneshot::Receiver<()>>,
    ) -> Result<Result<(), Failure>, HostError> {
        let (pedigree, root) = self.mesh.begin(None, START, &[]);
        // Every worker runs `start`, so a change made there would take
        // effect once per worker. It reads, and the host holds it to that.
        let context = Context {
            pedigree: Some(pedigree),
            path: vec![START.to_string()],
            reads: true,
            ..Context::default()
        };
        let faults = Mutex::new(Vec::new());
        let collect = |e: HostError| faults.lock().expect("faults lock").push(e);
        let started = self.serving(stopped, Some(context), &collect).await?;
        drop(root);
        if let Some(e) = faults.into_inner().expect("faults lock").into_iter().next() {
            return Err(e);
        }
        Ok(started.unwrap_or(Ok(())))
    }

    /// The serving loop. With `start`, it runs `lifecycle.start` in that
    /// context and the calls of its tree, sets the other jobs aside, and
    /// ends with what `start` gave; without, it serves every job until
    /// `stopped` fires or the mesh gives no more. Once `stopped` fires, it
    /// is taken, and every task is told the worker stops.
    async fn serving(
        &mut self,
        stopped: &mut Option<oneshot::Receiver<()>>,
        start: Option<Context>,
        fault: &(dyn Fn(HostError) + Send + Sync),
    ) -> Result<Option<Result<(), Failure>>, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        let inbox = &mut self.inbox;
        let backlog = &mut self.backlog;
        let hold_news = &mut self.hold_news;
        let mesh = &self.mesh;
        self.store
            .run_concurrent(async move |acc| {
                let driver = &mesh.driver;
                let budget: &Budget = &mesh.in_flight.budget;
                let only = start.as_ref().and_then(|c| c.pedigree).map(|p| p.root);
                let starting = start.is_some();
                let mut slots = Slots::default();
                let mut waiting: VecDeque<Job> = VecDeque::new();
                let mut news: VecDeque<super::holds::HoldNews> = VecDeque::new();
                let mut tasks: Vec<BoxFuture<'_, Ended>> = Vec::new();
                let mut started = None;
                if let Some(context) = start {
                    tasks.push(start_task(exports, acc, context));
                }
                let mut open = true;
                let serving = Serving {
                    exports,
                    acc,
                    driver,
                    budget,
                    only,
                };
                loop {
                    // Waiting calls start as slots free, in the order they
                    // came; a call of a tree that runs here starts at once.
                    prune(&mut waiting, driver);
                    let mut i = 0;
                    while i < waiting.len() {
                        if slots.admit(&waiting[i], only).is_some() {
                            let job = waiting.remove(i).expect("a waiting call");
                            serving.admit(job, &mut slots, &mut waiting, &mut tasks);
                        } else {
                            i += 1;
                        }
                    }
                    mesh.in_flight.waiting.send_replace(waiting.len());
                    if !slots.telling
                        && !starting
                        && let Some(next) = news.pop_front()
                    {
                        let held = Held {
                            news: true,
                            ..Held::default()
                        };
                        slots.start(held);
                        tasks.push(task(exports, acc, driver, held, Work::Hold(next), None));
                    }
                    if !open && tasks.is_empty() {
                        break;
                    }
                    let stop = async {
                        match stopped.as_mut() {
                            Some(stopped) => {
                                let _ = stopped.await;
                            }
                            None => std::future::pending().await,
                        }
                    };
                    // A waiting call ends by its deadline, even if nothing
                    // else happens.
                    let earliest = waiting.iter().filter_map(deadline_of).min();
                    let step = tokio::select! {
                        biased;
                        () = stop => Step::Stop,
                        () = until(driver, earliest) => Step::Late,
                        ended = ends(&mut tasks), if !tasks.is_empty() => Step::Ended(ended),
                        Some(told) = hold_news.recv(), if !starting => {
                            Step::Work(Work::Hold(told))
                        }
                        job = next_job(backlog, inbox), if open => match job {
                            Some(job) => Step::Work(Work::Job(job)),
                            None => Step::Closed,
                        },
                    };
                    match step {
                        Step::Stop => {
                            *stopped = None;
                            acc.with(|mut a| a.get().told_to_stop());
                            // `start` runs on to its end, which comes soon.
                            if !starting {
                                break;
                            }
                        }
                        Step::Late => {}
                        Step::Closed => open = false,
                        Step::Ended(ended) => {
                            slots.end(ended.held);
                            if let Err(e) = ended.outcome {
                                // A trap ends the instance: nothing more
                                // runs in it. The calls that wait for a
                                // slot wait for the next instance.
                                if e.trapped() {
                                    while let Some(job) = waiting.pop_back() {
                                        backlog.push_front(job);
                                    }
                                    return Err(e);
                                }
                                fault(e);
                            }
                            if ended.start {
                                started = ended.started;
                                break;
                            }
                        }
                        Step::Work(Work::Hold(told)) => news.push_back(told),
                        Step::Work(Work::Job(job)) => {
                            if let Some(refusal) = refusal(&job) {
                                answer(job, refusal);
                                continue;
                            }
                            serving.admit(job, &mut slots, &mut waiting, &mut tasks);
                        }
                    }
                }
                // What `start` left waiting is served next, in order.
                while let Some(job) = waiting.pop_back() {
                    backlog.push_front(job);
                }
                Ok(started)
            })
            .await
            .map_err(HostError::from)?
    }

    /// The flag that tells this worker's tasks it stops: set it before
    /// `stopped` fires, from outside the serving loop, which does not run
    /// while a task runs on without waiting.
    pub(crate) fn stopping(&self) -> Cancel {
        self.store.data().stopping()
    }

    /// Calls `lifecycle.stop`. Every task is told that the worker stops
    /// first, so that what still runs, `stop` too, ends within
    /// [`TICKS_TO_END`].
    pub async fn stop(&mut self) -> Result<(), HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        self.store
            .run_concurrent(async move |acc| {
                acc.with(|mut a| {
                    let state = a.get();
                    state.told_to_stop();
                    state.set_outside(Context::default());
                });
                let stop = acc.with(|mut a| {
                    let lifecycle = exports.lifecycle(&mut a);
                    exports.typed::<(), ()>(&mut a, lifecycle, "stop")
                })?;
                stop.call_concurrent(acc, ()).await?;
                Ok(())
            })
            .await?
    }

    /// Does one piece of work, alone.
    #[cfg(test)]
    pub(super) async fn one(&mut self, work: Work) -> Result<(), HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        self.store
            .run_concurrent(async move |acc| exports.work(acc, work).await)
            .await?
    }
}

impl Exports<'_> {
    /// The `lifecycle` export the component has.
    fn lifecycle(self, mut store: impl wasmtime::AsContextMut) -> &'static str {
        for name in LIFECYCLES {
            if self
                .instance
                .get_export_index(&mut store, None, name)
                .is_some()
            {
                return name;
            }
        }
        LIFECYCLES[1]
    }

    /// Calls `lifecycle.start`.
    /// Calls `lifecycle.start`, of level 2 or of level 1, whose errors
    /// differ.
    async fn start(self, acc: &Accessor<WorkerState>) -> Result<Result<(), Failure>, HostError> {
        let lifecycle = acc.with(|mut a| self.lifecycle(&mut a));
        if lifecycle == LIFECYCLES[0] {
            let start = acc.with(|mut a| {
                self.typed::<(), (Result<(), CallFailure>,)>(&mut a, lifecycle, "start")
            })?;
            let (started,) = start.call_concurrent(acc, ()).await?;
            return Ok(started.map_err(Failure::from));
        }
        let start = acc
            .with(|mut a| self.typed::<(), (Result<(), CallError>,)>(&mut a, lifecycle, "start"))?;
        let (started,) = start.call_concurrent(acc, ()).await?;
        Ok(started.map_err(Failure::from))
    }

    /// Does one piece of work, a job from the mesh or news of a hold.
    /// Errors of a call go back to its caller, and only a failure of the
    /// worker itself is returned.
    pub(super) async fn work(
        self,
        acc: &Accessor<WorkerState>,
        work: Work,
    ) -> Result<(), HostError> {
        self.work_in(acc, work, None).await
    }

    /// Does one piece of work, as [`work`](Self::work) does, as a call
    /// that `cancel` cancels.
    async fn work_in(
        self,
        acc: &Accessor<WorkerState>,
        work: Work,
        cancel: Option<Cancel>,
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
                peer,
                pedigree,
                deadline,
                path,
                told,
                reply,
                ..
            } => {
                let account = super::isolation::account_of(caller.as_deref(), peer);
                let mut path = path;
                path.push(function.clone());
                let reads =
                    acc.with(|mut a| a.get().mesh.law(&function) == noxerve_pkg::Law::ReadOnly);
                let context = Context {
                    caller,
                    pedigree,
                    deadline: Some(deadline),
                    path,
                    cancel,
                    reads,
                };
                let called = self
                    .call(
                        acc, &function, args, handles, sessions, context, account, told,
                    )
                    .await;
                let answer = match called {
                    Ok(Some(r)) => Ok((r.value, r.callables)),
                    // Its caller went another way, and nobody waits for it.
                    Ok(None) => return Ok(()),
                    Err(e) => Err(e.failure()),
                };
                let _ = reply.send(answer);
            }
            Job::Invoke {
                local_id,
                args,
                handles,
                peer,
                pedigree,
                deadline,
                reads,
                path,
                reply,
            } => {
                let invoker = super::isolation::account_of(None, peer);
                let mut path = path;
                path.push(invocation(local_id));
                // The closure runs under the law of the call that minted
                // it, and a call that reads invokes only one minted so.
                if let Some(refused) = crate::callables::law_refusal(reads, local_id) {
                    let _ = reply.send(Err(refused));
                    return Ok(());
                }
                let minted = super::renew::reads_of(local_id);
                let context = Context {
                    caller: None,
                    pedigree: Some(pedigree),
                    deadline: Some(deadline),
                    path,
                    cancel,
                    reads: minted,
                };
                let invoked = self.invoke(acc, local_id, &args, handles, context, invoker);
                let answer = match invoked.await {
                    Ok(Ok(r)) => Ok((r.value, r.callables)),
                    Ok(Err(f)) => Err(f),
                    Err(e) => Err(e.failure()),
                };
                let _ = reply.send(answer);
            }
            Job::Count(local_id, delta) => self.count(acc, local_id, delta).await?,
            Job::Closed(link) => {
                let sessions = acc.with(|mut a| a.get().sessions.remove(&link));
                let mut first = Ok(());
                for (n, session) in sessions.unwrap_or_default() {
                    // A session a running call borrows goes when it ends.
                    if let Err(e) = self.close(acc, (link, n), session).await {
                        first = first.and(Err(e));
                    }
                }
                first?;
            }
        }
        Ok(())
    }

    /// Drops the session `key` that its connection closed, or keeps it
    /// until no running call borrows it.
    async fn close(
        self,
        acc: &Accessor<WorkerState>,
        key: (u64, u64),
        session: ResourceAny,
    ) -> Result<(), HostError> {
        let now = acc.with(|mut a| {
            let mut lends = a.get().lends.lock().expect("lends lock");
            if lends.is_lent(key) {
                lends.closed.insert(key, session);
                None
            } else {
                Some(session)
            }
        });
        if let Some(session) = now {
            session.resource_drop_concurrent(acc).await?;
        }
        Ok(())
    }

    /// Drops the sessions closed while calls borrowed them, once none
    /// does. One that fails to drop does not keep the others.
    pub(super) async fn sweep(self, acc: &Accessor<WorkerState>) -> Result<(), HostError> {
        let free: Vec<ResourceAny> = acc.with(|mut a| {
            let mut lends = a.get().lends.lock().expect("lends lock");
            let keys: Vec<_> = lends
                .closed
                .keys()
                .copied()
                .filter(|&k| !lends.is_lent(k))
                .collect();
            keys.into_iter()
                .filter_map(|k| lends.closed.remove(&k))
                .collect()
        });
        let mut first = Ok(());
        for session in free {
            if let Err(e) = session.resource_drop_concurrent(acc).await {
                first = first.and(Err(HostError::from(e)));
            }
        }
        first
    }

    /// Closes the session that `args` names, `session:<n>`, on the client
    /// connection `sessions`, because its holder dropped it.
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
        let connection = sessions.ok_or_else(not_found)?;
        let session = acc
            .with(|mut a| a.get().sessions.get_mut(&connection)?.remove(&n))
            .ok_or_else(not_found)?;
        self.close(acc, (connection, n), session)
            .await
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?;
        Ok((Value::Null, Vec::new()))
    }

    /// Counts a reference NoXerve took (`+1`) or gave back (`-1`) to the
    /// callable `local_id`. Once none is left, the worker's
    /// `callables.drop` frees it.
    async fn count(
        self,
        acc: &Accessor<WorkerState>,
        local_id: u64,
        delta: i32,
    ) -> Result<(), HostError> {
        // A reference to a callable of an instance that ended counts for
        // nothing here.
        let generation = acc.with(|mut a| a.get().generation);
        let Some(local_id) = super::renew::local_of(generation, local_id) else {
            return Ok(());
        };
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
            let free =
                acc.with(|mut a| self.typed::<(u64,), ()>(&mut a, self.callables, "drop"))?;
            free.call_concurrent(acc, (local_id,)).await?;
        }
        Ok(())
    }
}
