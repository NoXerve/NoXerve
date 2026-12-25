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
//! dropped silently. The call never started, so its caller's NoXerve may
//! send it to another worker if the callee's law allows.
//!
//! A call in place that would come back to a function still waiting on
//! its chain in this worker is refused with a cycle, and so is a chain of
//! calls in place deeper than [`DEPTH`]. When a running call's deadline
//! passes or its caller stops waiting, the host answers for it at once and
//! cancels it ([`Cancel`]). The host cannot stop a guest task, so the
//! task's own waits on the host end, with `cancelled`, and the task ends
//! at its next wait. Then the slot and share it held are free again.

use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use noxerve_datatype::Value;
use noxerve_replication::effect::{RequestId, Root};
use tokio::sync::{mpsc, oneshot, watch};
use wasmtime::component::{Accessor, ResourceAny, TaskGroupHook, TaskGroupId};

use super::calls::{CALLABLES, Exports};
use super::{CallError, HostError, Hosted, SESSION, Work, WorkerState};
use crate::budget::{Budget, Permit};
use crate::driver::{BoxFuture, Deadline, Driver};
use crate::mesh::Answer;
use crate::pedigree::Pedigree;
use crate::serve::Job;
use crate::wire::{DROP_SESSION, Failure, FailureKind};

/// How many calls a worker runs at once, besides those of call trees it
/// already runs. A waiting task keeps its state in the instance, so this
/// bounds the instance's memory as much as its time.
pub(crate) const TASK_SLOTS: usize = 64;

/// How many admitted calls wait for a slot, at most, which is as many as
/// run.
pub(crate) const WAITING: usize = TASK_SLOTS;

/// How deep a chain of calls in place may be, in functions.
pub(crate) const DEPTH: usize = 16;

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

tokio::task_local! {
    /// The path of the call whose calls the current task sends, which a
    /// call that runs in place extends with its own function.
    static PATH: Vec<String>;
}

/// The path of the call whose calls the current task sends, if it runs on
/// behalf of a hosted call.
pub(crate) fn in_place_path() -> Vec<String> {
    PATH.try_with(Clone::clone).unwrap_or_default()
}

/// Runs `f` as the calls of a call whose path is `path`.
pub(super) async fn with_path<F: Future>(path: Vec<String>, f: F) -> F::Output {
    PATH.scope(path, f).await
}

/// The path of a call of `function` that arrives in place after `path`,
/// or the refusal of a call that would come back to a function on it, or
/// go deeper than [`DEPTH`].
pub(crate) fn chain(path: &[String], function: &str) -> Result<Vec<String>, Failure> {
    let mut next = path.to_vec();
    next.push(function.to_string());
    if path.iter().any(|f| f == function) {
        return Err(Failure::cycle(next));
    }
    if path.len() >= DEPTH {
        return Err(Failure::refused(format!(
            "a chain of calls in place is at most {DEPTH} deep"
        )));
    }
    Ok(next)
}

/// Set once the call that a task runs for is cancelled, because its
/// deadline passed or its caller stopped waiting.
pub(crate) type Cancel = Arc<watch::Sender<bool>>;

/// What a call runs for, which the calls it makes inherit.
#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    /// Who made it, as its credential says.
    pub(crate) caller: Option<Arc<crate::credentials::Caller>>,
    /// Its request id, root and mark. The calls it makes are its children.
    pub(crate) pedigree: Option<Pedigree>,
    /// When its caller stops waiting, by which the calls it makes end.
    /// `None` outside any call, where a call states its own bound.
    pub(crate) deadline: Option<Deadline>,
    /// The functions of the chain of calls in place it ends, on this
    /// worker, itself last.
    pub(crate) path: Vec<String>,
    /// Set when the call is cancelled.
    pub(crate) cancel: Option<Cancel>,
}

/// A running call's context, and how many times it sent each of its
/// calls. A call sent again is its next attempt.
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
    /// The context of what runs outside a job, which is `lifecycle.start`
    /// while it runs, and the hooks of holds.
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

    /// How many sends the context of what runs outside a job counts.
    #[cfg(test)]
    pub(crate) fn outside_attempts(&self) -> usize {
        self.outside.attempts.len()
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
    /// component sent it while running this call. A call without a
    /// pedigree sends each call under a new root, which no later send
    /// repeats, so nothing is kept for it.
    pub(super) fn attempt(&self, request: RequestId) -> u32 {
        let mut groups = self.groups.lock().expect("groups lock");
        let running = groups.running();
        if running.context.pedigree.is_none() {
            return 0;
        }
        let n = running.attempts.entry(request).or_insert(0);
        let attempt = *n;
        *n += 1;
        attempt
    }

    /// A future that ends once the call the component runs now is
    /// cancelled, and never outside a call. An import that waits ends its
    /// wait by it.
    pub(crate) fn cancelled(&self) -> impl Future<Output = ()> + Send + 'static {
        let cancel = self.context().cancel;
        async move {
            match cancel {
                Some(cancel) => {
                    let mut cancelled = cancel.subscribe();
                    drop(cancel);
                    let _ = cancelled.wait_for(|&c| c).await.is_ok();
                }
                None => std::future::pending().await,
            }
        }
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

    /// Sets the context of what runs outside a job, and forgets the sends
    /// counted for the one before.
    pub(super) fn set_outside(&self, context: Context) {
        let mut groups = self.groups.lock().expect("groups lock");
        groups.outside = Running {
            context,
            attempts: BTreeMap::new(),
        };
    }
}

/// The sessions lent to calls that run now, and those closed meanwhile,
/// which are dropped once no call borrows them.
#[derive(Default)]
pub(crate) struct Lends {
    /// How many running calls borrow each session, by connection and
    /// number.
    borrowed: BTreeMap<(u64, u64), usize>,
    /// The sessions closed while a call borrowed them.
    closed: BTreeMap<(u64, u64), ResourceAny>,
}

impl Lends {
    /// Whether a call borrows the session now.
    fn is_lent(&self, key: (u64, u64)) -> bool {
        self.borrowed.get(&key).is_some_and(|&n| n > 0)
    }
}

/// The sessions one call borrows. Dropping it, when the call ends or its
/// task is dropped, gives them back.
pub(crate) struct Lent {
    lends: Arc<Mutex<Lends>>,
    keys: Vec<(u64, u64)>,
}

impl Lent {
    /// Lends the sessions `numbers` of connection `connection` to a call.
    pub(super) fn new(lends: &Arc<Mutex<Lends>>, connection: u64, numbers: &[u64]) -> Lent {
        let keys: Vec<_> = numbers.iter().map(|&n| (connection, n)).collect();
        let mut all = lends.lock().expect("lends lock");
        for key in &keys {
            *all.borrowed.entry(*key).or_default() += 1;
        }
        Lent {
            lends: lends.clone(),
            keys,
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let mut all = self.lends.lock().expect("lends lock");
        for key in &self.keys {
            match all.borrowed.get_mut(key) {
                Some(n) if *n > 1 => *n -= 1,
                _ => {
                    all.borrowed.remove(key);
                }
            }
        }
    }
}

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
    started: Option<Result<(), CallError>>,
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
                                if matches!(ran, Ran::Late) {
                                    let _ = reply.send(Err(Failure::new(
                                        FailureKind::Timeout,
                                        "the deadline passed while the call ran",
                                    )));
                                }
                                drop(reply);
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
        stopped: &mut oneshot::Receiver<()>,
        fault: &(dyn Fn(HostError) + Send + Sync),
    ) -> Result<(), HostError> {
        self.serving(Some(stopped), None, fault).await?;
        Ok(())
    }

    /// Calls `lifecycle.start`, as the first call of a new call tree, while
    /// the loop serves the calls in place that it makes. Other jobs wait
    /// for [`serve`](Self::serve). The calls `start` makes have no deadline
    /// to inherit, so each states its own.
    pub async fn start(&mut self) -> Result<Result<(), CallError>, HostError> {
        let (pedigree, root) = self.mesh.begin(None, START, &[]);
        let context = Context {
            pedigree: Some(pedigree),
            path: vec![START.to_string()],
            ..Context::default()
        };
        let faults = Mutex::new(Vec::new());
        let collect = |e: HostError| faults.lock().expect("faults lock").push(e);
        let started = self.serving(None, Some(context), &collect).await?;
        drop(root);
        if let Some(e) = faults.into_inner().expect("faults lock").into_iter().next() {
            return Err(e);
        }
        Ok(started.unwrap_or(Ok(())))
    }

    /// The serving loop. With `start`, it runs `lifecycle.start` in that
    /// context and the calls of its tree, sets the other jobs aside, and
    /// ends with what `start` gave; without, it serves every job until
    /// `stopped` fires or the mesh gives no more.
    async fn serving(
        &mut self,
        mut stopped: Option<&mut oneshot::Receiver<()>>,
        start: Option<Context>,
        fault: &(dyn Fn(HostError) + Send + Sync),
    ) -> Result<Option<Result<(), CallError>>, HostError> {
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
                        match stopped.as_deref_mut() {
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
                        Step::Stop => break,
                        Step::Late => {}
                        Step::Closed => open = false,
                        Step::Ended(ended) => {
                            slots.end(ended.held);
                            if let Err(e) = ended.outcome {
                                fault(e);
                            }
                            if ended.start {
                                started = ended.started;
                                break;
                            }
                        }
                        Step::Work(Work::Hold(told)) => news.push_back(told),
                        Step::Work(Work::Job(job)) => {
                            if let Job::Call { function, path, .. } = &job
                                && let Err(refusal) = chain(path, function)
                            {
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
                started
            })
            .await
            .map_err(HostError::from)
    }

    /// Calls `lifecycle.stop`.
    pub async fn stop(&mut self) -> Result<(), HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
        };
        self.store
            .run_concurrent(async move |acc| {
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
    async fn start(self, acc: &Accessor<WorkerState>) -> Result<Result<(), CallError>, HostError> {
        let start = acc.with(|mut a| {
            let lifecycle = self.lifecycle(&mut a);
            self.typed::<(), (Result<(), CallError>,)>(&mut a, lifecycle, "start")
        })?;
        let (started,) = start.call_concurrent(acc, ()).await?;
        Ok(started)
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
                pedigree,
                deadline,
                path,
                reply,
                ..
            } => {
                let mut path = path;
                path.push(function.clone());
                let context = Context {
                    caller,
                    pedigree,
                    deadline: Some(deadline),
                    path,
                    cancel,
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
                    path: Vec::new(),
                    cancel,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn path(fs: &[&str]) -> Vec<String> {
        fs.iter().map(|f| f.to_string()).collect()
    }

    #[test]
    fn a_call_that_comes_back_in_place_is_a_cycle_with_its_path() {
        let refused = chain(&path(&["p.f", "p.g"]), "p.f").unwrap_err();
        assert_eq!(
            refused.local,
            Some(crate::wire::Local::Cycle(path(&["p.f", "p.g", "p.f"])))
        );
        assert_eq!(
            chain(&path(&["p.f"]), "p.g").unwrap(),
            path(&["p.f", "p.g"])
        );
    }

    #[test]
    fn a_session_stays_lent_until_every_call_that_borrows_it_ends() {
        let lends: Arc<Mutex<Lends>> = Arc::default();
        let lent = |key| lends.lock().unwrap().is_lent(key);
        let first = Lent::new(&lends, 1, &[5, 6]);
        let second = Lent::new(&lends, 1, &[5]);
        assert!(lent((1, 5)) && lent((1, 6)));
        // Another connection's session of the same number is not lent.
        assert!(!lent((2, 5)));
        drop(first);
        assert!(lent((1, 5)), "the second call still borrows it");
        assert!(!lent((1, 6)));
        drop(second);
        assert!(!lent((1, 5)));
        assert!(lends.lock().unwrap().borrowed.is_empty());
    }

    #[test]
    fn a_chain_in_place_deeper_than_its_bound_is_refused() {
        let deep: Vec<String> = (0..DEPTH).map(|i| format!("p.f{i}")).collect();
        let refused = chain(&deep, "p.last").unwrap_err();
        assert!(matches!(
            refused.local,
            Some(crate::wire::Local::Refused(_))
        ));
        assert!(chain(&deep[1..], "p.last").is_ok());
    }
}
