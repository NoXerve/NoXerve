//! The `call` import: a component's calls to its own service's functions,
//! one at a time or gathered, with values as elements
//! ([`super::elements`]).
//!
//! No argument names a worker, a deadline or an attempt. A call carries
//! the deadline, caller and pedigree of the call the component runs, goes
//! where the `calls` state machine sends it, and is sent again only as the
//! callee's law allows. Each import gives up the store while it waits, so
//! the instance's other tasks run meanwhile.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use noxerve_datatype::Value;
use tokio::sync::Notify;
use wasmtime::component::{Accessor, HasSelf, Resource};

use super::bindings::noxerve::platform::call::{self, Failure as WitFailure, Route};
use super::bindings::noxerve::platform::values::Value as WitValue;
use super::tasks::REFUSED;
use super::{WorkerState, elements};
use crate::callables::Handle;
use crate::driver::{Deadline, Task};
use crate::machines::calls::TRIES;
use crate::mesh::{Answer, CALL_DEADLINE, Mesh, Origin};
use crate::pedigree::RootGuard;
use crate::wire::{Failure, FailureKind};

/// An open `call.gather`: the calls added to it, and their answers.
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
    /// How many answers have still to arrive.
    waiting: usize,
}

impl Drop for GatherRef {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl From<Failure> for WitFailure {
    fn from(f: Failure) -> Self {
        match f.kind {
            FailureKind::NotFound => WitFailure::NotFound(f.message),
            FailureKind::Unavailable => match f.message.strip_prefix(REFUSED) {
                Some(why) => WitFailure::Refused(why.trim_start().to_string()),
                None => WitFailure::Unavailable(f.message),
            },
            FailureKind::Denied => WitFailure::Denied(f.message),
            FailureKind::Invalid => WitFailure::Invalid(f.message),
            FailureKind::Timeout => WitFailure::Cancelled,
            FailureKind::Failed => WitFailure::Remote(f.message),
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
    /// The root the call opened, when the component runs no call: kept
    /// open until the call ends.
    root: Option<RootGuard>,
    /// The first worker to try, as the times the component sent the same
    /// call while running this one count.
    again: u32,
}

impl Prepared {
    /// Sends the call as `route` says, and gives its answer.
    async fn routed(self, route: Route) -> Answer {
        let Prepared {
            mesh,
            function,
            args,
            handles,
            deadline,
            from,
            root,
            again,
        } = self;
        // This worker is one of the group's: the call may run here, in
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
        let answer = mesh
            .routed(order, true, again, function, args, handles, deadline, from)
            .await;
        drop(root);
        answer
    }
}

impl WorkerState {
    /// The deadline of the calls the component makes now: that of the call
    /// it runs, or the host's own outside one.
    pub(super) fn call_deadline(&self) -> Deadline {
        self.context()
            .deadline
            .unwrap_or_else(|| self.mesh.driver.deadline(CALL_DEADLINE))
    }

    /// A value from the guest: its elements, and its callables, which the host
    /// takes.
    fn take_value(
        &mut self,
        v: WitValue,
    ) -> wasmtime::Result<Result<(Value, Vec<Handle>), Failure>> {
        let handles = self.take_callables(v.callables)?;
        Ok(match elements::unflatten(v.elements, handles.len()) {
            Ok(value) => Ok((value, handles)),
            Err(e) => Err(Failure::new(FailureKind::Invalid, e)),
        })
    }

    /// A value for the guest.
    fn give_value(&mut self, value: &Value, handles: Vec<Handle>) -> wasmtime::Result<WitValue> {
        Ok(WitValue {
            elements: elements::flatten(value),
            callables: self.give_callables(handles)?,
        })
    }

    /// An answer, for the guest.
    fn give_answer(&mut self, answer: Answer) -> wasmtime::Result<Result<WitValue, WitFailure>> {
        Ok(match answer {
            Ok((value, handles)) => Ok(self.give_value(&value, handles)?),
            Err(f) => Err(f.into()),
        })
    }

    /// Readies a call of `function` with `args`, a list of one value per
    /// parameter, as a child of the call the component runs.
    fn prepare(
        &mut self,
        function: String,
        args: WitValue,
    ) -> wasmtime::Result<Result<Prepared, Failure>> {
        let (value, handles) = match self.take_value(args)? {
            Ok(taken) => taken,
            Err(f) => return Ok(Err(f)),
        };
        let Value::List(args) = value else {
            return Ok(Err(Failure::new(
                FailureKind::Invalid,
                "the arguments of a call are a list, one value per parameter",
            )));
        };
        let deadline = self.call_deadline();
        let caller = self.context().caller;
        let (pedigree, root, again) = self.begin(&function, &args);
        Ok(Ok(Prepared {
            mesh: self.mesh.clone(),
            function,
            args,
            handles,
            deadline,
            from: Origin {
                caller,
                pedigree: Some(pedigree),
                ..Default::default()
            },
            root,
            again,
        }))
    }
}

impl call::Host for WorkerState {}

impl super::bindings::noxerve::platform::values::Host for WorkerState {}

impl<T: Send> call::HostWithStore<T> for HasSelf<WorkerState> {
    async fn call(
        accessor: &Accessor<T, Self>,
        route: Route,
        function: String,
        args: WitValue,
    ) -> wasmtime::Result<Result<WitValue, WitFailure>> {
        let prepared = accessor.with(|mut s| s.get().prepare(function, args))?;
        let answer = match prepared {
            Ok(call) => call.routed(route).await,
            Err(f) => Err(f),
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
    ) -> wasmtime::Result<u32> {
        let prepared = self.prepare(function, args)?;
        let g = self.table.get_mut(&gather)?;
        let tag = g.next;
        g.next = g.next.wrapping_add(1);
        g.shared.answers.lock().expect("gather lock").waiting += 1;
        let shared = g.shared.clone();
        let task = self.mesh.driver.spawn(async move {
            let answer = match prepared {
                Ok(call) => call.routed(route).await,
                Err(f) => Err(f),
            };
            arrive(&shared, tag, answer);
        });
        self.table.get_mut(&gather)?.tasks.push(task);
        Ok(tag)
    }

    async fn add_all(
        &mut self,
        gather: Resource<GatherRef>,
        function: String,
        args: WitValue,
    ) -> wasmtime::Result<u32> {
        // Every worker of the group, this one too: it runs its call in
        // place.
        let me = self.me;
        let workers: Vec<_> = self.mesh.view().members().to_vec();
        let prepared = self.prepare(function, args)?;
        let g = self.table.get_mut(&gather)?;
        let tag = g.next;
        g.next = g.next.wrapping_add(1);
        let shared = g.shared.clone();
        let call = match prepared {
            Ok(call) => call,
            Err(f) => {
                shared.answers.lock().expect("gather lock").waiting += 1;
                arrive(&shared, tag, Err(f));
                return Ok(tag);
            }
        };
        shared.answers.lock().expect("gather lock").waiting += workers.len();
        let call = Arc::new(call);
        let mut tasks = Vec::with_capacity(workers.len());
        for worker in workers {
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
                    call.mesh
                        .call_local(function, args, handles, from, call.deadline)
                        .await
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
                arrive(&shared, tag, answer);
            }));
        }
        self.table.get_mut(&gather)?.tasks.extend(tasks);
        Ok(tag)
    }

    async fn drop(&mut self, gather: Resource<GatherRef>) -> wasmtime::Result<()> {
        self.table.delete(gather)?;
        Ok(())
    }
}

/// Gives a gather the answer of its call `tag`.
fn arrive(shared: &Gathered, tag: u32, answer: Answer) {
    let mut answers = shared.answers.lock().expect("gather lock");
    answers.waiting -= 1;
    answers.ready.push_back((tag, answer));
    drop(answers);
    shared.arrived.notify_waiters();
}

impl<T: Send> call::HostGatherWithStore<T> for HasSelf<WorkerState> {
    async fn next(
        accessor: &Accessor<T, Self>,
        gather: Resource<GatherRef>,
    ) -> wasmtime::Result<Option<(u32, Result<WitValue, WitFailure>)>> {
        let shared = accessor.with(|mut s| s.get().table.get(&gather).map(|g| g.shared.clone()))?;
        let (tag, answer) = loop {
            let arrived = shared.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            {
                let mut answers = shared.answers.lock().expect("gather lock");
                if let Some(next) = answers.ready.pop_front() {
                    break next;
                }
                if answers.waiting == 0 {
                    return Ok(None);
                }
            }
            arrived.await;
        };
        let answer = accessor.with(|mut s| s.get().give_answer(answer))?;
        Ok(Some((tag, answer)))
    }
}
