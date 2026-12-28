//! The `call` import of API level 2, through which a component calls its
//! own service's functions, one at a time or gathered, with values as
//! elements ([`super::elements`]).
//!
//! No argument names a worker or an attempt. A call carries the caller and
//! pedigree of the call the component runs, and ends by its deadline, or
//! sooner if the component says so. A call made outside any call states
//! its own bound. It goes where the `calls` state machine sends it, and is
//! sent again only as the callee's law allows. Each import gives up the
//! store while it waits, so the instance's other tasks run meanwhile.
//!
//! Every call the component makes takes a share of the worker's budget
//! while it is outstanding ([`crate::budget`]), and a call that finds none
//! left is refused at once.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_datatype::Value;
use tokio::sync::Notify;
use wasmtime::component::{Accessor, HasSelf, Resource};

use super::bindings::platform::call::{self, Route};
use super::bindings::platform::values::Value as WitValue;
use super::guest::MAX_WITHIN;
use super::tasks::{refused, with_path};
use super::{CallFailure, WorkerState, elements};
use crate::budget::Permit;
use crate::callables::Handle;
use crate::driver::{Deadline, Task};
use crate::machines::calls::TRIES;
use crate::mesh::{Answer, Mesh, Origin};
use crate::pedigree::RootGuard;

/// An open `call.gather`, with the calls added to it and their answers.
pub struct GatherRef {
    /// The tag of the next call added.
    next: u32,
    /// What the calls' tasks and `next` share.
    shared: Arc<Gathered>,
    /// The calls' tasks, stopped when the gather is dropped.
    tasks: Vec<Task>,
}

/// The answers of a gather's calls, as they end.
#[derive(Default)]
struct Gathered {
    answers: Mutex<Answers>,
    /// Told when an answer arrives.
    arrived: Notify,
}

#[derive(Default)]
struct Answers {
    /// The answers not yet taken, in the order they arrived.
    ready: VecDeque<(u32, Answer)>,
    /// How many answers have still to arrive, by tag: one for a call of
    /// `add`, one for each worker for a call of `add-all`.
    waiting: BTreeMap<u32, usize>,
    /// Set once the call the gather runs for is cancelled: its calls are
    /// stopped, each answer still to arrive is `cancelled`, and the gather
    /// sends nothing more.
    cancelled: bool,
}

impl Answers {
    /// Counts `n` answers to arrive for `tag`.
    fn expect(&mut self, tag: u32, n: usize) {
        if n > 0 {
            *self.waiting.entry(tag).or_default() += n;
        }
    }

    /// Takes one answer still to arrive, if there is one, and gives its
    /// tag.
    fn take_waiting(&mut self) -> Option<u32> {
        let mut first = self.waiting.first_entry()?;
        let tag = *first.key();
        *first.get_mut() -= 1;
        if *first.get() == 0 {
            first.remove();
        }
        Some(tag)
    }
}

impl Drop for GatherRef {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// A call ready to go out, with everything it needs from the store.
struct Prepared {
    mesh: Arc<Mesh>,
    function: String,
    args: Vec<Value>,
    handles: Vec<Handle>,
    deadline: Deadline,
    from: Origin,
    /// The root the call opened, when the component runs no call, kept
    /// open until the call ends.
    root: Option<RootGuard>,
    /// The first worker to try, as the times the component sent the same
    /// call while running this one count.
    again: u32,
    /// The path of the call that makes it, which a call in place extends.
    path: Vec<String>,
}

impl Prepared {
    /// Sends the call as `route` says, and gives its answer. `permit` is
    /// its share of the budget, given back when it ends.
    async fn routed(self, route: Route, permit: Permit) -> Answer {
        let Prepared {
            mesh,
            function,
            args,
            handles,
            deadline,
            from,
            root,
            again,
            path,
        } = self;
        // This worker is one of the group's, so the call may run here, in
        // place, as a task of the same instance. A keyed `once` function
        // runs here as anywhere, through its effect record.
        let members = mesh.view().members().len();
        let order = match route {
            Route::Any => None,
            Route::Key(key) => {
                let at = again as usize % members.max(1);
                let order = mesh.key_order(&key, true, at + TRIES);
                Some(order[at.min(order.len())..].to_vec())
            }
        };
        let sent = mesh.routed(order, true, again, function, args, handles, deadline, from);
        let answer = with_path(path, sent).await;
        drop((root, permit));
        answer
    }
}

impl WorkerState {
    /// The deadline of a call the component makes now. It is that of the
    /// call the component runs, or `shorten` from now if that is sooner,
    /// and never later. Outside any call there is nothing to inherit, and
    /// the call must give `shorten`. A `shorten` past the host's limit
    /// leaves the inherited deadline, which no deadline the host takes is
    /// past; outside any call it is refused.
    fn call_deadline(&self, shorten: Option<u64>) -> Result<Deadline, CallFailure> {
        let inherited = self.context().deadline;
        let stated = match shorten.map(Duration::from_nanos) {
            Some(d) if d > MAX_WITHIN && inherited.is_some() => None,
            Some(d) if d > MAX_WITHIN => {
                return Err(CallFailure::Invalid(format!(
                    "a deadline {d:?} away is past the host's limit of a day, {MAX_WITHIN:?}"
                )));
            }
            Some(d) => Some(self.mesh.driver.deadline(d)),
            None => None,
        };
        match (inherited, stated) {
            (Some(inherited), Some(stated)) => Ok(inherited.min(stated)),
            (Some(inherited), None) => Ok(inherited),
            (None, Some(stated)) => Ok(stated),
            (None, None) => Err(CallFailure::Invalid(
                "a call made outside any call has no deadline to inherit, so it states its own \
                 with `shorten`"
                    .into(),
            )),
        }
    }

    /// A share of the budget for one call the component makes, or its
    /// refusal, counted.
    fn permit(&self) -> Result<Permit, CallFailure> {
        let budget = &self.mesh.in_flight.budget;
        budget.take().ok_or_else(|| {
            budget.count_refusal();
            CallFailure::from(refused())
        })
    }

    /// A value from the guest, with its elements and its callables, which
    /// the host takes.
    pub(in crate::host) fn take_value(
        &mut self,
        v: WitValue,
    ) -> wasmtime::Result<Result<(Value, Vec<Handle>), CallFailure>> {
        let handles = self.take_callables(v.callables)?;
        Ok(match elements::unflatten(v.elements, handles.len()) {
            Ok(value) => Ok((value, handles)),
            Err(e) => Err(CallFailure::Invalid(e)),
        })
    }

    /// A value for the guest.
    pub(in crate::host) fn give_value(
        &mut self,
        value: &Value,
        handles: Vec<Handle>,
    ) -> wasmtime::Result<WitValue> {
        Ok(WitValue {
            elements: elements::flatten(value),
            callables: self.give_callables(handles)?,
        })
    }

    /// An answer, for the guest.
    fn give_answer(&mut self, answer: Answer) -> wasmtime::Result<Result<WitValue, CallFailure>> {
        Ok(match answer {
            Ok((value, handles)) => Ok(self.give_value(&value, handles)?),
            Err(f) => Err(CallFailure::from(f)),
        })
    }

    /// Readies a call of `function` with `args`, a list of one value per
    /// parameter, as a child of the call the component runs.
    fn prepare(
        &mut self,
        function: String,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<Prepared, CallFailure>> {
        let (value, handles) = match self.take_value(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        if let Err(f) = self.may_call(&function, Some(self.mesh.law(&function))) {
            return Ok(Err(f.into()));
        }
        let Value::List(args) = value else {
            return Ok(Err(CallFailure::Invalid(
                "the arguments of a call are a list, one value per parameter".into(),
            )));
        };
        let deadline = match self.call_deadline(shorten) {
            Ok(d) => d,
            Err(e) => return Ok(Err(e)),
        };
        let context = self.context();
        let (pedigree, root, again) = self.begin(&function, &args);
        Ok(Ok(Prepared {
            mesh: self.mesh.clone(),
            function,
            args,
            handles,
            deadline,
            from: Origin {
                caller: context.caller,
                pedigree: Some(pedigree),
                ..Default::default()
            },
            root,
            again,
            path: context.path,
        }))
    }
}

/// An invocation ready to go out, with everything it needs from the store.
struct Invocation {
    mesh: Arc<Mesh>,
    target: Handle,
    args: Value,
    handles: Vec<Handle>,
    parent: Option<crate::pedigree::Pedigree>,
    deadline: Deadline,
    reads: bool,
    /// The path of the call that makes it, which the invocation extends
    /// when the callable runs on this worker.
    path: Vec<String>,
}

impl Invocation {
    /// Invokes the callable, and gives its answer. `permit` is its share of
    /// the budget, given back when it ends.
    async fn run(self, permit: Permit) -> Answer {
        let Invocation {
            mesh,
            target,
            args,
            handles,
            parent,
            deadline,
            reads,
            path,
        } = self;
        let invoked = mesh.invoke(&target, args, handles, parent, deadline, reads);
        let answer = with_path(path, invoked).await;
        drop(permit);
        answer
    }
}

impl WorkerState {
    /// Readies an invocation of `callable` with `args`, as a child of the
    /// call the component runs, under that call's law. The callable's owner
    /// holds it to the law it was made under, this worker as any other.
    fn prepare_invoke(
        &mut self,
        callable: &Resource<Handle>,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<Invocation, CallFailure>> {
        let target = self.table.get(callable)?.duplicate();
        let (args, handles) = match self.take_value(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        let deadline = match self.call_deadline(shorten) {
            Ok(d) => d,
            Err(e) => return Ok(Err(e)),
        };
        let context = self.context();
        Ok(Ok(Invocation {
            mesh: self.mesh.clone(),
            target,
            args,
            handles,
            parent: context.pedigree,
            deadline,
            reads: context.reads,
            path: context.path,
        }))
    }
}

impl call::Host for WorkerState {}

impl super::bindings::platform::values::Host for WorkerState {}

impl<T: Send> call::HostWithStore<T> for HasSelf<WorkerState> {
    async fn call(
        accessor: &Accessor<T, Self>,
        route: Route,
        function: String,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<WitValue, CallFailure>> {
        let prepared = accessor.with(|mut s| -> wasmtime::Result<_> {
            let state = s.get();
            let permit = match state.permit() {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            let cancelled = state.cancelled();
            Ok(state
                .prepare(function, args, shorten)?
                .map(|p| (p, permit, cancelled)))
        })?;
        let (call, permit, cancelled) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => return Ok(Err(e)),
        };
        // Once the call this task runs for is cancelled, so is this one.
        let answer = tokio::select! {
            answer = call.routed(route, permit) => answer,
            () = cancelled => return Ok(Err(CallFailure::Cancelled)),
        };
        accessor.with(|mut s| s.get().give_answer(answer))
    }

    async fn invoke(
        accessor: &Accessor<T, Self>,
        callable: Resource<Handle>,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<WitValue, CallFailure>> {
        let prepared = accessor.with(|mut s| -> wasmtime::Result<_> {
            let state = s.get();
            let permit = match state.permit() {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            let cancelled = state.cancelled();
            Ok(state
                .prepare_invoke(&callable, args, shorten)?
                .map(|i| (i, permit, cancelled)))
        })?;
        let (invocation, permit, cancelled) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => return Ok(Err(e)),
        };
        // The store is given up while the callable runs, wherever it runs,
        // so a callable of this worker runs as another task of this
        // instance. Once the call this task runs for is cancelled, so is
        // the invocation.
        let answer = tokio::select! {
            answer = invocation.run(permit) => answer,
            () = cancelled => return Ok(Err(CallFailure::Cancelled)),
        };
        accessor.with(|mut s| s.get().give_answer(answer))
    }
}

impl call::HostGather for WorkerState {
    async fn new(&mut self) -> wasmtime::Result<Resource<GatherRef>> {
        Ok(self.table.push(GatherRef {
            next: 0,
            shared: Default::default(),
            tasks: Vec::new(),
        })?)
    }

    async fn add(
        &mut self,
        gather: Resource<GatherRef>,
        route: Route,
        function: String,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<u32, CallFailure>> {
        if self.gather_cancelled(&gather)? {
            return Ok(Err(CallFailure::Cancelled));
        }
        let permit = match self.permit() {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        let call = match self.prepare(function, args, shorten)? {
            Ok(call) => call,
            Err(e) => return Ok(Err(e)),
        };
        let g = self.table.get_mut(&gather)?;
        let tag = g.next;
        g.next = g.next.wrapping_add(1);
        g.shared.answers.lock().expect("gather lock").expect(tag, 1);
        let shared = g.shared.clone();
        let task = self.mesh.driver.spawn(async move {
            let answer = call.routed(route, permit).await;
            arrive(&shared, tag, answer);
        });
        self.table.get_mut(&gather)?.tasks.push(task);
        Ok(Ok(tag))
    }

    async fn add_all(
        &mut self,
        gather: Resource<GatherRef>,
        function: String,
        args: WitValue,
        shorten: Option<u64>,
    ) -> wasmtime::Result<Result<u32, CallFailure>> {
        if self.gather_cancelled(&gather)? {
            return Ok(Err(CallFailure::Cancelled));
        }
        // Every worker of the group, this one too, which runs its call in
        // place. Each takes a share of the budget, or none goes out.
        let me = self.me;
        let workers: Vec<_> = self.mesh.view().members().to_vec();
        let mut permits = Vec::with_capacity(workers.len());
        for _ in &workers {
            match self.permit() {
                Ok(p) => permits.push(p),
                Err(e) => return Ok(Err(e)),
            }
        }
        let call = match self.prepare(function, args, shorten)? {
            Ok(call) => call,
            Err(e) => return Ok(Err(e)),
        };
        let g = self.table.get_mut(&gather)?;
        let tag = g.next;
        g.next = g.next.wrapping_add(1);
        let shared = g.shared.clone();
        (shared.answers.lock().expect("gather lock")).expect(tag, workers.len());
        let call = Arc::new(call);
        let mut tasks = Vec::with_capacity(workers.len());
        for (worker, permit) in workers.into_iter().zip(permits) {
            let (call, shared) = (call.clone(), shared.clone());
            tasks.push(self.mesh.driver.spawn(async move {
                let handles = call.handles.iter().map(Handle::duplicate).collect();
                let pedigree = call
                    .from
                    .pedigree
                    .expect("a prepared call has its pedigree");
                let answer = if worker == me {
                    let (function, args) = (call.function.clone(), call.args.clone());
                    let from = call.from.clone();
                    let here = call
                        .mesh
                        .call_local(function, args, handles, from, call.deadline);
                    with_path(call.path.clone(), here).await
                } else {
                    call.mesh
                        .peer_call(
                            worker,
                            &call.function,
                            call.args.clone(),
                            handles,
                            call.from.caller.as_deref(),
                            pedigree,
                            call.deadline,
                        )
                        .await
                };
                drop(permit);
                arrive(&shared, tag, answer);
            }));
        }
        self.table.get_mut(&gather)?.tasks.extend(tasks);
        Ok(Ok(tag))
    }

    async fn drop(&mut self, gather: Resource<GatherRef>) -> wasmtime::Result<()> {
        self.table.delete(gather)?;
        Ok(())
    }
}

/// Gives a gather the answer of its call `tag`, unless the gather was
/// cancelled: then that answer is `cancelled`, as `next` gives it.
fn arrive(shared: &Gathered, tag: u32, answer: Answer) {
    let mut answers = shared.answers.lock().expect("gather lock");
    if answers.cancelled {
        return;
    }
    if let Some(n) = answers.waiting.get_mut(&tag) {
        *n -= 1;
        if *n == 0 {
            answers.waiting.remove(&tag);
        }
    }
    answers.ready.push_back((tag, answer));
    drop(answers);
    shared.arrived.notify_waiters();
}

impl GatherRef {
    /// Cancels the gather: its calls stop, each answer still to arrive is
    /// `cancelled`, and it sends no more.
    fn cancel(&self) {
        let mut answers = self.shared.answers.lock().expect("gather lock");
        if !answers.cancelled {
            answers.cancelled = true;
            drop(answers);
            for task in &self.tasks {
                task.abort();
            }
        }
    }
}

impl WorkerState {
    /// Whether `gather` may send no more calls: the call it runs for is
    /// cancelled, now or before, which cancels the gather.
    fn gather_cancelled(&mut self, gather: &Resource<GatherRef>) -> wasmtime::Result<bool> {
        let cancelled = self.is_cancelled();
        let g = self.table.get(gather)?;
        if cancelled {
            g.cancel();
        }
        Ok(g.shared.answers.lock().expect("gather lock").cancelled)
    }
}

impl<T: Send> call::HostGatherWithStore<T> for HasSelf<WorkerState> {
    async fn next(
        accessor: &Accessor<T, Self>,
        gather: Resource<GatherRef>,
    ) -> wasmtime::Result<Option<(u32, Result<WitValue, CallFailure>)>> {
        let (shared, cancelled) = accessor.with(|mut s| {
            let state = s.get();
            let shared = state.table.get(&gather).map(|g| g.shared.clone());
            shared.map(|shared| (shared, state.cancelled()))
        })?;
        tokio::pin!(cancelled);
        let (tag, answer) = loop {
            let arrived = shared.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            {
                let mut answers = shared.answers.lock().expect("gather lock");
                if let Some(next) = answers.ready.pop_front() {
                    break next;
                }
                // Each call that a cancel stopped answers `cancelled`, so
                // that `none` still means that every call has answered.
                if answers.cancelled {
                    return Ok(answers
                        .take_waiting()
                        .map(|tag| (tag, Err(CallFailure::Cancelled))));
                }
                if answers.waiting.is_empty() {
                    return Ok(None);
                }
            }
            // Once the call this task runs for is cancelled, the gather's
            // calls stop, and it sends no more.
            tokio::select! {
                () = arrived => {}
                () = &mut cancelled => {
                    accessor.with(|mut s| -> wasmtime::Result<()> {
                        s.get().table.get(&gather)?.cancel();
                        Ok(())
                    })?;
                }
            }
        };
        let answer = accessor.with(|mut s| s.get().give_answer(answer))?;
        Ok(Some((tag, answer)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Failure, FailureKind};

    #[test]
    fn a_call_that_ends_by_its_deadline_is_cancelled_at_level_two() {
        let late = Failure::new(FailureKind::Timeout, "the deadline passed");
        assert!(matches!(CallFailure::from(late), CallFailure::Cancelled));
        assert!(matches!(
            CallFailure::from(refused()),
            CallFailure::Refused(_)
        ));
    }
}
