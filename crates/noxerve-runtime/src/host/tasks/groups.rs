//! Which call each group of tasks runs for, and the sessions lent to the
//! calls that run now.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_replication::effect::RequestId;
use tokio::sync::watch;
use wasmtime::component::{ResourceAny, TaskGroupHook, TaskGroupId};

use super::TICKS_TO_END;
use crate::driver::Deadline;
use crate::host::WorkerState;
use crate::pedigree::Pedigree;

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
    /// Whether its law is `read-only`, the law of the function it calls,
    /// or for an invocation that of the call that minted the callable. Such
    /// a call changes nothing, so the host refuses every import that would.
    pub(crate) reads: bool,
}

/// A running call's context, and how many times it sent each of its
/// calls. A call sent again is its next attempt.
#[derive(Default)]
struct Running {
    context: Context,
    attempts: BTreeMap<RequestId, u32>,
    /// The epoch ticks it has run since its call's deadline passed or its
    /// worker was told to stop.
    ticks: u32,
}

/// The context of each group of tasks, and which group runs now.
pub(crate) struct Groups {
    current: Option<TaskGroupId>,
    of: BTreeMap<TaskGroupId, Running>,
    /// The context of what runs outside a job, which is `lifecycle.start`
    /// while it runs, the hooks of holds and `lifecycle.stop`.
    outside: Running,
    /// Set once the worker is told to stop, which cancels every task.
    stopping: Cancel,
    /// Whether the component is of API level 2, whose calls end by the
    /// deadline of the call they run for, and whose tasks the CPU bound
    /// ends. Level 1 keeps its own rules.
    level_two: bool,
    /// Whether what runs now reads, kept up to date as the running group
    /// changes, for what outlives a call and is used in another, such as a
    /// file stream.
    reading: Arc<AtomicBool>,
}

impl Default for Groups {
    fn default() -> Self {
        Groups::new(false)
    }
}

impl Groups {
    /// The groups of a component of API level 2, if `level_two`, or of
    /// level 1.
    pub(crate) fn new(level_two: bool) -> Self {
        Groups {
            current: None,
            of: BTreeMap::new(),
            outside: Running::default(),
            stopping: Arc::new(watch::channel(false).0),
            level_two,
            reading: Arc::default(),
        }
    }

    /// Shares the flag `stopping` of the instance that this one replaces,
    /// which the worker sets when it stops.
    pub(crate) fn share_stopping(&mut self, stopping: Cancel) {
        self.stopping = stopping;
    }
}

/// Why an instance ended: a task ran [`TICKS_TO_END`] epoch ticks once
/// the deadline of its call passed, or once its worker was told to stop,
/// and never ended.
#[derive(Debug)]
pub(crate) struct Stuck {
    /// The function it ran, or `None` outside any call.
    function: Option<String>,
    /// Whether its worker was told to stop, rather than its deadline
    /// passed.
    stopping: bool,
    /// The deadline of the call it ran for, as a tick of the worker's
    /// pacer, if it had one.
    deadline: Option<u64>,
    /// Who made that call, as its credential names them.
    caller: Option<String>,
}

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.function {
            Some(function) => write!(f, "`{function}`")?,
            None => write!(f, "a hook of a hold or `lifecycle.stop`")?,
        }
        // The subject comes from a credential: printed escaped and quoted.
        if let Some(caller) = &self.caller {
            write!(f, ", called by {caller:?},")?;
        }
        write!(f, " ran {TICKS_TO_END} epoch ticks after ")?;
        match (self.stopping, self.deadline) {
            (true, _) => write!(
                f,
                "the worker was told to stop without ending: it must wait or \
                 yield once its worker stops"
            ),
            (false, Some(tick)) => write!(
                f,
                "its deadline passed (tick {tick} of the pacer) without ending: it \
                 must wait or yield within its deadline"
            ),
            (false, None) => write!(
                f,
                "its deadline passed without ending: it must wait or yield within \
                 its deadline"
            ),
        }
    }
}

impl std::error::Error for Stuck {}

impl Groups {
    fn running(&mut self) -> &mut Running {
        let current = self.current;
        match current.and_then(|g| self.of.get_mut(&g)) {
            Some(running) => running,
            None => &mut self.outside,
        }
    }

    /// Makes [`Groups::reading`] say whether what runs now reads.
    fn refresh(&mut self) {
        let reads = self.running().context.reads;
        self.reading.store(reads, Ordering::Relaxed);
    }

    /// Whether what runs now reads, shared, for what outlives a call.
    pub(crate) fn reading(&self) -> Arc<AtomicBool> {
        self.reading.clone()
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
        let mut groups = self.0.lock().expect("groups lock");
        groups.current = Some(id);
        groups.refresh();
        Ok(())
    }

    fn handle_exit(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        let mut groups = self.0.lock().expect("groups lock");
        groups.current = None;
        groups.refresh();
        Ok(())
    }

    fn handle_finish(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        self.0.lock().expect("groups lock").of.remove(&id);
        Ok(())
    }
}

impl WorkerState {
    /// The context of the call the component runs now.
    pub(in crate::host) fn context(&self) -> Context {
        let mut groups = self.groups.lock().expect("groups lock");
        groups.running().context.clone()
    }

    /// The function the component runs now, if its law is `read-only`.
    /// Such a call changes nothing, so the host refuses every import that
    /// would change something, whatever language or form the component
    /// was written in.
    pub(in crate::host) fn reads(&self) -> Option<String> {
        let mut groups = self.groups.lock().expect("groups lock");
        let context = &groups.running().context;
        let function = context.path.last().map(|f| format!("`{f}`"));
        context
            .reads
            .then(|| function.unwrap_or_else(|| "the callable".into()))
    }

    /// Refuses `what`, an import that changes something, with `refused`
    /// in a call whose law is `read-only`.
    pub(in crate::host) fn may_change(&self, what: &str) -> Result<(), crate::wire::Failure> {
        match self.reads() {
            Some(function) => Err(crate::wire::Failure::read_only(format!(
                "{function} reads, and {what} changes something"
            ))),
            None => Ok(()),
        }
    }

    /// Refuses a call of `function` in a call whose law is `read-only`,
    /// unless `function` is `read-only` too, as `law` says.
    pub(in crate::host) fn may_call(
        &self,
        function: &str,
        law: Option<noxerve_pkg::Law>,
    ) -> Result<(), crate::wire::Failure> {
        if law == Some(noxerve_pkg::Law::ReadOnly) {
            return Ok(());
        }
        self.may_change(&format!("a call of `{function}`, which is not read-only,"))
    }

    /// The attempt that sending `request` now is, counting the times the
    /// component sent it while running this call. A call without a
    /// pedigree sends each call under a new root, which no later send
    /// repeats, so nothing is kept for it.
    pub(in crate::host) fn attempt(&self, request: RequestId) -> u32 {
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
    /// cancelled, or once the worker is told to stop. An import that waits
    /// ends its wait by it.
    pub(crate) fn cancelled(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let (cancel, stopping) = {
            let mut groups = self.groups.lock().expect("groups lock");
            let cancel = groups.running().context.cancel.clone();
            (cancel, groups.stopping.subscribe())
        };
        let cancel = cancel.map(|c| c.subscribe());
        async move {
            let mut stopping = stopping;
            let cancelled = async move {
                match cancel {
                    Some(mut cancel) => {
                        let _ = cancel.wait_for(|&c| c).await.is_ok();
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = stopping.wait_for(|&s| s) => {}
                () = cancelled => {}
            }
        }
    }

    /// The flag that tells every task the worker stops. It is set from
    /// outside the store too, since the serving loop does not run while a
    /// task runs on without waiting.
    pub(in crate::host) fn stopping(&self) -> Cancel {
        self.groups.lock().expect("groups lock").stopping.clone()
    }

    /// Tells every task that the worker stops: their waits end, and each
    /// that runs on counts its ticks from now.
    pub(in crate::host) fn told_to_stop(&self) {
        let groups = self.groups.lock().expect("groups lock");
        groups.stopping.send_replace(true);
    }

    /// Whether the component is of API level 2.
    pub(in crate::host) fn level_two(&self) -> bool {
        self.groups.lock().expect("groups lock").level_two
    }

    /// Whether the call the component runs now is cancelled, or the worker
    /// told to stop, as [`cancelled`](Self::cancelled) ends then.
    pub(in crate::host) fn is_cancelled(&self) -> bool {
        let mut groups = self.groups.lock().expect("groups lock");
        let stopping = *groups.stopping.borrow();
        let running = groups.running();
        stopping || (running.context.cancel.as_ref()).is_some_and(|c| *c.borrow())
    }

    /// What the store of a component of API level 2 does at an epoch tick,
    /// while the component runs. It yields to the other tasks of the
    /// process, unless the task that runs has run [`TICKS_TO_END`] ticks
    /// since its call's deadline passed or the worker was told to stop:
    /// then the instance ends, with [`Stuck`].
    ///
    /// A caller that goes away cancels its call, whose waits on the host
    /// end, but counts no tick: the call's own deadline still bounds it, so
    /// that one caller that leaves, or a gather that drops a call it no
    /// longer needs, never ends the instance for every other caller.
    pub(in crate::host) fn tick(&self) -> wasmtime::Result<wasmtime::UpdateDeadline> {
        let mut groups = self.groups.lock().expect("groups lock");
        // The serving loop does not run while a task runs on without
        // waiting, so what ends the task is read here: the worker told to
        // stop, or the call's deadline passed.
        let stopping = *groups.stopping.borrow();
        let running = groups.running();
        let late = (running.context.deadline).is_some_and(|d| self.mesh.driver.passed(d));
        let counts = stopping || late;
        // A test waits on the ticks the store saw, and on what they counted.
        #[cfg(test)]
        (self.mesh.in_flight.epochs).send_modify(|(seen, counted)| {
            *seen += 1;
            *counted += u64::from(counts);
        });
        if counts {
            running.ticks += 1;
            if running.ticks > TICKS_TO_END {
                let context = &running.context;
                return Err(wasmtime::Error::new(Stuck {
                    function: context.path.last().cloned(),
                    stopping,
                    deadline: context.deadline.map(|d| d.tick()),
                    caller: context.caller.as_ref().map(|c| c.subject.clone()),
                }));
            }
        }
        Ok(wasmtime::UpdateDeadline::Yield(1))
    }

    /// Gives the call that `group` started the context it runs for.
    pub(in crate::host) fn enter(&self, group: TaskGroupId, context: Context) {
        let running = Running {
            context,
            ..Running::default()
        };
        let mut groups = self.groups.lock().expect("groups lock");
        groups.of.insert(group, running);
        groups.refresh();
    }

    /// Sets the context of what runs outside a job, and forgets the sends
    /// counted for the one before.
    pub(in crate::host) fn set_outside(&self, context: Context) {
        let mut groups = self.groups.lock().expect("groups lock");
        groups.outside = Running {
            context,
            ..Running::default()
        };
        groups.refresh();
    }
}

/// The sessions lent to calls that run now, and those closed meanwhile,
/// which are dropped once no call borrows them.
#[derive(Default)]
pub(crate) struct Lends {
    /// How many running calls borrow each session, by connection and
    /// number.
    pub(super) borrowed: BTreeMap<(u64, u64), usize>,
    /// The sessions closed while a call borrowed them.
    pub(super) closed: BTreeMap<(u64, u64), ResourceAny>,
}

impl Lends {
    /// Whether a call borrows the session now.
    pub(super) fn is_lent(&self, key: (u64, u64)) -> bool {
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
    pub(in crate::host) fn new(
        lends: &Arc<Mutex<Lends>>,
        connection: u64,
        numbers: &[u64],
    ) -> Lent {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
