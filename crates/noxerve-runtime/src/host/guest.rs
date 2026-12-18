//! What the platform imports do for the component: callables, its group,
//! calls to other workers, declared state and the log.

use noxerve_datatype::Value;
use noxerve_pkg::StateKind;
use noxerve_placement::WorkerId;
use wasmtime::component::Resource;
use wasmtime_wasi::{WasiCtxView, WasiView};

use super::bindings::noxerve::platform::{group, log, peer, state, types};
use super::{OWN_CALLABLE, StoreRef, WitError, WitPayload, WorkerState};
use crate::callables::{CallableRef, Handle, Route};
use crate::mesh::{Answer, Mesh};
use crate::pedigree::Pedigree;
use crate::spaces::wasi::SpacesView;
use crate::wire::Stored;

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
        SpacesView {
            ctx: &self.spaces,
            table: &mut self.table,
        }
    }

    /// Takes the callables a guest passed in. Each own callable that leaves
    /// the worker is counted from now on.
    fn take_callables(&mut self, handles: Vec<Resource<Handle>>) -> wasmtime::Result<Vec<Handle>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.delete(h)?.counted(self.mesh.counts())))
            .collect()
    }

    /// Hands callables to the guest as new handles.
    fn give_callables(&mut self, handles: Vec<Handle>) -> wasmtime::Result<Vec<Resource<Handle>>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.push(h)?))
            .collect()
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
        if own {
            // The SDK runs its own closure when it sees this answer.
            return Ok(Err(WitError::Invalid(if handles.is_empty() {
                format!("{OWN_CALLABLE}{}", name.local_id)
            } else {
                "this callable belongs to the calling worker, which cannot pass it \
                 callables through the host; call the function directly"
                    .into()
            })));
        }
        let answer = self
            .mesh
            .invoke(&target, value, handles, self.pedigree)
            .await;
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

    async fn place(&mut self, key: Vec<u8>, k: u32) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(self.mesh.place(&key, k as usize))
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

impl WorkerState {
    /// The pedigree of a call of `function` with `args` that the component
    /// makes: a child of the call it runs, or a new root; and the attempt
    /// it is, counting the times the component sent the same call while
    /// running this one.
    pub(super) fn begin(
        &mut self,
        function: &str,
        args: &[Value],
    ) -> (Pedigree, Option<crate::pedigree::RootGuard>, u32) {
        let (pedigree, root) = self.mesh.begin(self.pedigree, function, args);
        let n = self.attempts.entry(pedigree.request).or_insert(0);
        let attempt = *n;
        *n += 1;
        (pedigree, root, attempt)
    }

    /// Sends a peer call once to the worker `choose` picks for its
    /// pedigree and attempt, with the deadline of every peer call.
    async fn call_chosen(
        &mut self,
        choose: impl FnOnce(&Mesh, &Pedigree, u32) -> Option<WorkerId>,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, attempt) = self.begin(&function, &args);
        let Some(target) = choose(&self.mesh, &pedigree, attempt) else {
            return Ok(Err(WitError::Invalid(format!(
                "`{function}` has no other worker to run on; this worker calls its own functions directly"
            ))));
        };
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let answer = self
            .mesh
            .attempt(
                target,
                &function,
                &args,
                handles,
                crate::mesh::Origin {
                    caller: self.caller.clone(),
                    pedigree: Some(pedigree),
                    ..Default::default()
                },
                deadline,
                false,
            )
            .await;
        self.answer(answer)
    }
}

impl peer::Host for WorkerState {
    async fn call(
        &mut self,
        target: WorkerId,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        if target == self.me {
            return Ok(Err(WitError::Invalid(format!(
                "`{function}` is this worker's own function; call it directly"
            ))));
        }
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, _) = self.begin(&function, &args);
        let answer = self
            .mesh
            .peer_call(
                target,
                &function,
                args,
                handles,
                self.caller.as_deref(),
                pedigree,
            )
            .await;
        self.answer(answer)
    }

    async fn call_any(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        // Attempt n draws its two choices at the call's request id and n.
        let choose = |mesh: &Mesh, p: &Pedigree, n: u32| mesh.choose_any(false, &[], &p.request, n);
        self.call_chosen(choose, function, args).await
    }

    async fn call_key(
        &mut self,
        key: Vec<u8>,
        attempt: u32,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let choose = |mesh: &Mesh, _: &Pedigree, _: u32| {
            let others = mesh.view().members().len().saturating_sub(1);
            let at = (attempt as usize).checked_rem(others)?;
            mesh.key_order(&key, false, at + 1).get(at).copied()
        };
        self.call_chosen(choose, function, args).await
    }

    async fn broadcast(
        &mut self,
        function: String,
        args: WitPayload,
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
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect()),
        };
        let (pedigree, _root, _) = self.begin(&function, &args);
        let answers = self
            .mesh
            .broadcast(&function, args, handles, self.caller.clone(), pedigree)
            .await;
        let mut out = Vec::with_capacity(answers.len());
        for (w, answer) in answers {
            out.push((w, self.answer(answer)?));
        }
        Ok(out)
    }

    async fn caller(&mut self) -> wasmtime::Result<Option<peer::CallerInfo>> {
        Ok(self.caller.as_deref().map(|c| peer::CallerInfo {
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
