//! What the platform imports do for the component: callables, its group,
//! calls to other workers, declared state and the log.

use std::time::Duration;

use noxerve_datatype::Value;
use noxerve_pkg::StateKind;
use noxerve_placement::WorkerId;
use wasmtime::component::Resource;
use wasmtime_wasi::{WasiCtxView, WasiView};

use super::bindings::platform::{group, log, peer, state, types};
use super::{NO_OTHER_WORKER, OWN_CALLABLE, StoreRef, WitError, WitPayload, WorkerState};
use crate::callables::{CallableRef, Handle, Route};
use crate::driver::{BoxFuture, Deadline};
use crate::machines::calls::TRIES;
use crate::mesh::{Answer, CALL_DEADLINE};
use crate::pedigree::Pedigree;
use crate::spaces::wasi::SpacesView;
use crate::wire::Stored;
use crate::wire::{Failure, FailureKind};

/// How the `invalid` error begins that refuses a component of level 2
/// that calls one of its own callables through level 1's `callable.call`.
pub(super) const OWN_AT_LEVEL_TWO: &str = "this callable belongs to the calling worker, which \
                                           level 1's `callable.call` cannot enter again";

impl WasiView for WorkerState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WorkerState {
    /// The worker's `wasi:filesystem`.
    pub(super) fn spaces(&mut self) -> SpacesView<'_> {
        let reading: std::sync::Arc<dyn crate::spaces::wasi::Reading> = self.groups.clone();
        SpacesView {
            ctx: &self.spaces,
            table: &mut self.table,
            reading,
        }
    }

    /// Takes the callables a guest passed in. Each own callable that leaves
    /// the worker is counted from now on.
    pub(super) fn take_callables(
        &mut self,
        handles: Vec<Resource<Handle>>,
    ) -> wasmtime::Result<Vec<Handle>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.delete(h)?.counted(self.mesh.counts())))
            .collect()
    }

    /// Hands callables to the guest as new handles, all of them or none.
    /// If its resource table cannot take them all, none stays in it and
    /// the references they hold are let go.
    pub(super) fn give_callables(
        &mut self,
        handles: Vec<Handle>,
    ) -> wasmtime::Result<Vec<Resource<Handle>>> {
        Ok(super::isolation::push_all(&mut self.table, handles)?)
    }

    /// A payload from the guest: its value and its callables.
    pub(super) fn take(
        &mut self,
        p: WitPayload,
    ) -> wasmtime::Result<Result<(Value, Vec<Handle>), WitError>> {
        let handles = self.take_callables(p.callables)?;
        let decoded = noxerve_datatype::Payload {
            data: p.data,
            callables: vec![(); handles.len()],
        }
        .decode();
        Ok(match decoded {
            Ok(value) => Ok((value, handles)),
            Err(e) => Err(WitError::Invalid(e.to_string())),
        })
    }

    /// A payload for the guest.
    pub(super) fn give(
        &mut self,
        value: &Value,
        handles: Vec<Handle>,
    ) -> wasmtime::Result<WitPayload> {
        let n = handles.len();
        let data = noxerve_datatype::Payload::encode(value, vec![(); n])?.data;
        Ok(WitPayload {
            data,
            callables: self.give_callables(handles)?,
        })
    }

    /// An answer from the mesh, for the guest.
    fn answer(&mut self, answer: Answer) -> wasmtime::Result<Result<WitPayload, WitError>> {
        Ok(match answer {
            Ok((value, handles)) => Ok(self.give(&value, handles)?),
            Err(f) => Err(f.into()),
        })
    }
}

impl types::Host for WorkerState {}

impl types::HostCallable for WorkerState {
    async fn new(&mut self, local_id: u64) -> wasmtime::Result<Resource<Handle>> {
        // Its id names this instance, so that a handle to it reaches no
        // callable of a later one.
        let reads = self.reads().is_some();
        let Some(local_id) = super::renew::mint(self.generation, local_id, reads) else {
            return Err(wasmtime::Error::msg(format!(
                "the callable id {local_id} is past the ids a component may choose"
            )));
        };
        Ok(self.table.push(Handle::own_uncounted(CallableRef {
            owner: self.me,
            local_id,
        }))?)
    }

    async fn call(
        &mut self,
        callable: Resource<Handle>,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let handle = self.table.get(&callable)?;
        let name = handle.name();
        let own = name.owner == self.me && !matches!(handle.route, Route::Import(_));
        let target = handle.duplicate();
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        // A callable runs under the law of the call that minted it, so a
        // call that reads invokes only one minted in a call that reads. Its
        // owner checks that, here for this worker's own.
        let reading = self.reads();
        let reads = reading.is_some();
        if own {
            // A callable of an instance that ended is gone.
            let Some(local_id) = super::renew::local_of(self.generation, name.local_id) else {
                return Ok(Err(WitError::NotFound(super::renew::GONE.into())));
            };
            let minted = super::renew::reads_of(name.local_id);
            if let Some(function) = reading.filter(|_| !minted) {
                let refusal = Failure::read_only(format!(
                    "{function} reads, and this callable was minted in a call that changes \
                     something"
                ));
                return Ok(Err(refusal.into()));
            }
            // A component of level 2 invokes its own callables through
            // `call.invoke`, which gives up the store while it waits, and
            // this import, which holds it, cannot run them.
            if self.level_two() {
                return Ok(Err(WitError::Invalid(format!(
                    "{OWN_AT_LEVEL_TWO}; invoke it with `call.invoke`"
                ))));
            }
            // A component of level 1 runs its own closure in place, under
            // the law of the call that runs now, so one minted in a call
            // that reads may not run so inside a call that changes
            // something. Every other worker runs it as a call that reads.
            if minted && !reads {
                let function = self.context().path.last().cloned().unwrap_or_default();
                return Ok(Err(WitError::Invalid(format!(
                    "`{function}` changes something, and this callable was minted in a call \
                     that reads, so its own worker runs it only in a call that reads"
                ))));
            }
            // The component runs its own closure when it sees this answer.
            return Ok(Err(WitError::Invalid(if handles.is_empty() {
                format!("{OWN_CALLABLE}{local_id}")
            } else {
                "this callable belongs to the calling worker, which cannot pass it \
                 callables through the host; call the function directly"
                    .into()
            })));
        }
        // The host's own deadline, and at API level 2 never later than the
        // deadline of the call the component runs; ended with that call.
        let deadline = match self.wait(None) {
            Ok(d) => d,
            Err(e) => return Ok(Err(e)),
        };
        let cancelled = self.cancelled_at_level_two();
        let context = self.context();
        let invoked =
            (self.mesh).invoke(&target, value, handles, context.pedigree, deadline, reads);
        let invoked = super::tasks::with_path(context.path, invoked);
        let answer = tokio::select! {
            answer = invoked => answer,
            () = cancelled => Err(cancelled_call()),
        };
        self.answer(answer)
    }

    async fn drop(&mut self, callable: Resource<Handle>) -> wasmtime::Result<()> {
        self.table.delete(callable)?;
        Ok(())
    }
}

impl group::Host for WorkerState {
    async fn my_id(&mut self) -> wasmtime::Result<WorkerId> {
        Ok(self.me)
    }

    async fn peers(&mut self) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(self.mesh.view().members().to_vec())
    }
}

/// The arguments of a peer call: the payload's value is the list of
/// arguments, one per parameter.
pub(super) fn arguments(value: Value) -> Result<Vec<Value>, WitError> {
    match value {
        Value::List(args) => Ok(args),
        _ => Err(WitError::Invalid(
            "the arguments of a peer call are a list, one value per parameter".into(),
        )),
    }
}

/// The failure of a call that the component made for a call that was
/// cancelled meanwhile: it ended with that call, as by its deadline.
fn cancelled_call() -> Failure {
    Failure::new(
        FailureKind::Timeout,
        "the call it was made for was cancelled",
    )
}

/// The longest deadline a component may give a call to other workers: a
/// day. A longer one is refused, never shortened.
pub(crate) const MAX_WITHIN: Duration = Duration::from_secs(24 * 60 * 60);

impl WorkerState {
    /// The deadline of a call to other workers that the component makes
    /// now: `within` nanoseconds from now, as the component gives it, or
    /// the host's own deadline if it gives none. At API level 2 it is never
    /// later than the deadline of the call the component runs, which the
    /// call inherits; level 1 keeps its own rule.
    fn wait(&self, within: Option<u64>) -> Result<Deadline, WitError> {
        let wait = match within.map(Duration::from_nanos) {
            None => CALL_DEADLINE,
            Some(within) if within > MAX_WITHIN => {
                return Err(WitError::Invalid(format!(
                    "a deadline {within:?} away is past the host's limit of a day, {MAX_WITHIN:?}"
                )));
            }
            Some(within) => within,
        };
        let stated = self.mesh.driver.deadline(wait);
        Ok(match self.context().deadline {
            Some(inherited) if self.level_two() => inherited.min(stated),
            _ => stated,
        })
    }

    /// Ends once the call the component runs now is cancelled, at API
    /// level 2, so that the calls it makes to other workers end with it;
    /// never at level 1, whose calls keep their own rule.
    pub(super) fn cancelled_at_level_two(&self) -> BoxFuture<'static, ()> {
        if self.level_two() {
            Box::pin(self.cancelled())
        } else {
            Box::pin(std::future::pending())
        }
    }

    /// The pedigree of a call of `function` with `args` that the component
    /// makes: a child of the call it runs, or a new root; and the attempt
    /// it is, counting the times the component sent the same call while
    /// running this one.
    pub(super) fn begin(
        &mut self,
        function: &str,
        args: &[Value],
    ) -> (Pedigree, Option<crate::pedigree::RootGuard>, u32) {
        let (pedigree, root) = self.mesh.begin(self.context().pedigree, function, args);
        let attempt = self.attempt(pedigree.request);
        (pedigree, root, attempt)
    }

    /// Sends a peer call to other workers as any call is routed, ending
    /// `within` nanoseconds from now, or by the host's own deadline. It is
    /// the component's try number `attempt`, or else the number of times it
    /// sent the same call. With a `key`, that many workers of the key's
    /// order are left out.
    async fn call_routed(
        &mut self,
        key: Option<(Vec<u8>, u32)>,
        function: String,
        args: WitPayload,
        within: Option<u64>,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        if let Err(f) = self.may_call(&function, Some(self.mesh.law(&function))) {
            return Ok(Err(f.into()));
        }
        let (args, deadline) = match arguments(value).and_then(|a| Ok((a, self.wait(within)?))) {
            Ok(both) => both,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, again) = self.begin(&function, &args);
        let others = self.mesh.view().members().len().saturating_sub(1);
        if others == 0 {
            return Ok(Err(WitError::Invalid(format!(
                "{NO_OTHER_WORKER} `{function}` has no other worker to run on; this worker calls its own functions directly"
            ))));
        }
        let first = key.as_ref().map_or(again, |&(_, attempt)| attempt);
        let order = key.map(|(key, attempt)| {
            let at = attempt as usize % others;
            let order = self.mesh.key_order(&key, false, at + TRIES);
            order[at.min(order.len())..].to_vec()
        });
        let from = crate::mesh::Origin {
            caller: self.context().caller,
            pedigree: Some(pedigree),
            ..Default::default()
        };
        let cancelled = self.cancelled_at_level_two();
        let sent = self
            .mesh
            .routed(order, false, first, function, args, handles, deadline, from);
        let answer = tokio::select! {
            answer = sent => answer,
            () = cancelled => Err(cancelled_call()),
        };
        self.answer(answer)
    }

    /// `peer.broadcast` of `function`, ending `within` nanoseconds from
    /// now, or by the host's own deadline.
    async fn broadcast_by(
        &mut self,
        function: String,
        args: WitPayload,
        within: Option<u64>,
    ) -> wasmtime::Result<Vec<(WorkerId, Result<WitPayload, WitError>)>> {
        let others: Vec<WorkerId> = self
            .mesh
            .view()
            .members()
            .iter()
            .copied()
            .filter(|&w| w != self.me)
            .collect();
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect()),
        };
        if let Err(f) = self.may_call(&function, Some(self.mesh.law(&function))) {
            let e = WitError::from(f);
            return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect());
        }
        let (args, deadline) = match arguments(value).and_then(|a| Ok((a, self.wait(within)?))) {
            Ok(both) => both,
            Err(e) => return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect()),
        };
        let (pedigree, _root, _) = self.begin(&function, &args);
        let caller = self.context().caller;
        let cancelled = self.cancelled_at_level_two();
        let sent = (self.mesh).broadcast(&function, args, handles, caller, pedigree, deadline);
        let answers = tokio::select! {
            answers = sent => answers,
            () = cancelled => others.iter().map(|&w| (w, Err(cancelled_call()))).collect(),
        };
        let mut out = Vec::with_capacity(answers.len());
        for (w, answer) in answers {
            out.push((w, self.answer(answer)?));
        }
        Ok(out)
    }
}

impl peer::Host for WorkerState {
    async fn call_any(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.call_routed(None, function, args, None).await
    }

    async fn call_any_within(
        &mut self,
        function: String,
        args: WitPayload,
        within: u64,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.call_routed(None, function, args, Some(within)).await
    }

    async fn call_key(
        &mut self,
        key: Vec<u8>,
        attempt: u32,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.call_routed(Some((key, attempt)), function, args, None)
            .await
    }

    async fn call_key_within(
        &mut self,
        key: Vec<u8>,
        attempt: u32,
        function: String,
        args: WitPayload,
        within: u64,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.call_routed(Some((key, attempt)), function, args, Some(within))
            .await
    }

    async fn broadcast(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Vec<(WorkerId, Result<WitPayload, WitError>)>> {
        self.broadcast_by(function, args, None).await
    }

    async fn broadcast_within(
        &mut self,
        function: String,
        args: WitPayload,
        within: u64,
    ) -> wasmtime::Result<Vec<(WorkerId, Result<WitPayload, WitError>)>> {
        self.broadcast_by(function, args, Some(within)).await
    }

    async fn caller(&mut self) -> wasmtime::Result<Option<peer::CallerInfo>> {
        Ok(self.context().caller.as_deref().map(|c| peer::CallerInfo {
            subject: c.subject.clone(),
            groups: c.groups.clone(),
            credential_id: c.id.0.clone(),
            issuer: c.issuer.to_vec(),
        }))
    }
}

impl state::Host for WorkerState {}

impl state::HostStore for WorkerState {
    async fn open(
        &mut self,
        name: String,
    ) -> wasmtime::Result<Result<Resource<StoreRef>, WitError>> {
        match self.declared.get(&name) {
            None => Ok(Err(WitError::NotFound(format!(
                "no [state.{name}] in the manifest"
            )))),
            Some(StateKind::Map | StateKind::Register) => {
                Ok(Ok(self.table.push(StoreRef { name })?))
            }
            Some(kind) => Ok(Err(WitError::Invalid(format!(
                "[state.{name}] is a {kind:?}; a store opens maps and registers"
            )))),
        }
    }

    async fn get(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
    ) -> wasmtime::Result<Result<Option<WitPayload>, WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let mesh = self.mesh.clone();
        match mesh.state.get(&mesh, &name, &key).await {
            Ok(Some(stored)) => {
                let handles = stored
                    .callables
                    .iter()
                    .map(|&(owner, local_id)| Handle::named(CallableRef { owner, local_id }))
                    .collect();
                Ok(Ok(Some(WitPayload {
                    data: stored.data,
                    callables: self.give_callables(handles)?,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(f) => Ok(Err(f.into())),
        }
    }

    async fn put(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
        value: WitPayload,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let handles = self.take_callables(value.callables)?;
        if let Err(f) = self.may_change("a write to declared state") {
            return Ok(Err(f.into()));
        }
        // State keeps callables by name, and keeps this worker's own alive.
        let callables = handles
            .into_iter()
            .map(|h| {
                let n = h.pin(self.mesh.counts());
                (n.owner, n.local_id)
            })
            .collect();
        let stored = Stored {
            data: value.data,
            callables,
        };
        let mesh = self.mesh.clone();
        Ok(mesh
            .state
            .put(&mesh, &name, key, Some(stored))
            .await
            .map_err(Into::into))
    }

    async fn remove(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
    ) -> wasmtime::Result<Result<(), WitError>> {
        if let Err(f) = self.may_change("a removal from declared state") {
            return Ok(Err(f.into()));
        }
        let name = self.table.get(&store)?.name.clone();
        let mesh = self.mesh.clone();
        Ok(mesh
            .state
            .put(&mesh, &name, key, None)
            .await
            .map_err(Into::into))
    }

    async fn drop(&mut self, store: Resource<StoreRef>) -> wasmtime::Result<()> {
        self.table.delete(store)?;
        Ok(())
    }
}

impl log::Host for WorkerState {
    async fn write(&mut self, level: log::Level, message: String) -> wasmtime::Result<()> {
        eprintln!("[{level:?}] {}#{}: {message}", self.service, self.me);
        Ok(())
    }
}
