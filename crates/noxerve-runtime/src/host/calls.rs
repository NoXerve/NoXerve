//! Calls into the component: its exports by name, its laws and access
//! rules, and the callables that go in and come out.

use noxerve_datatype::Value;
use noxerve_pkg::{Law, Manifest};
use wasmtime::AsContextMut;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{
    Accessor, Component, ComponentNamedList, Func, Instance, Lift, Lower, Resource, ResourceAny,
    ResourceType, Type, TypedFunc, Val,
};

use super::bindings::platform::values::Value as WitValue;
use super::tasks::{Context, Lent};
use super::{
    CallError, CallFailure, HostError, Hosted, Reply, SESSION, WitPayload, WorkerState, short_name,
};
use crate::callables::Handle;
use crate::effects::EffectKey;
use crate::serve::Told;
use crate::wire::{Failure, FailureKind};

/// The `callables` export `component` has, level 2's or level 1's. A worker
/// looks it up once, since every instance of its component has the same.
pub(super) fn callables_of(component: &Component) -> &'static str {
    if component.get_export_index(None, CALLABLES[0]).is_some() {
        CALLABLES[0]
    } else {
        CALLABLES[1]
    }
}

/// A failure to give the guest a value. A full resource table means a busy
/// worker, and any other failure stays as it is.
fn table_full(e: wasmtime::Error) -> HostError {
    if e.downcast_ref::<wasmtime::component::ResourceTableError>()
        .is_some()
    {
        HostError::Busy("the worker's resource table is full".into())
    } else {
        HostError::Wasm(e)
    }
}

/// The platform interfaces through which the host calls the worker's
/// callables, level 2's first. Level 2's `invoke` is async, so a callable
/// may wait while the instance runs its other tasks; level 1's holds the
/// store until it returns.
const CALLABLES: [&str; 2] = [
    "noxerve:platform/callables@1.2.0",
    "noxerve:platform/callables@0.1.0",
];

/// What finds the worker's exports, which are its instance and the
/// interfaces its manifest declares. The tasks of the worker's store
/// share it.
#[derive(Clone, Copy)]
pub(super) struct Exports<'a> {
    pub(super) instance: Instance,
    pub(super) manifest: &'a Manifest,
    /// The `callables` export of the component ([`callables_of`]).
    pub(super) callables: &'static str,
}

impl Hosted {
    /// Invokes one of this worker's callables, as if a holder of the
    /// handle had called it. Its failure is given as level 1's error.
    #[cfg(test)]
    pub async fn invoke(
        &mut self,
        local_id: u64,
        args: &Value,
    ) -> Result<Result<Value, CallError>, HostError> {
        Ok(self
            .invoke_with(local_id, args, Vec::new())
            .await?
            .map(|r| r.value))
    }

    /// [`Hosted::invoke`], with the callables `args` refers to.
    #[cfg(test)]
    pub async fn invoke_with(
        &mut self,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
    ) -> Result<Result<Reply, CallError>, HostError> {
        let worker = super::isolation::Account::Worker;
        self.invoke_as(local_id, args, handles, worker).await
    }

    /// [`Hosted::invoke_with`], as an invocation of `invoker`.
    #[cfg(test)]
    pub(super) async fn invoke_as(
        &mut self,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
        invoker: super::isolation::Account,
    ) -> Result<Result<Reply, CallError>, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        let invoked = self
            .store
            .run_concurrent(async move |acc| {
                exports
                    .invoke(acc, local_id, args, handles, Context::default(), invoker)
                    .await
            })
            .await??;
        Ok(invoked.map_err(CallError::from))
    }

    /// The functions this worker exports from its own interfaces, as
    /// `interface.function` (resource functions as
    /// `interface.[constructor]session`, `interface.[method]session.greet`).
    pub fn functions(&self) -> Vec<String> {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                        out.push(format!("{short}.{function}"));
                    }
                }
            }
        }
        out
    }

    /// The law of each function [`Hosted::functions`] lists, from the
    /// manifest's `[laws]`, under both names a call may use: with the
    /// interface's short name (`greet.echo`) and with its full name
    /// (`example:hello/greet@0.1.0.echo`). A function without a law, which
    /// a checked package cannot have, is `once`. With each, its effect key
    /// if it names one: the position of the parameter, and the function's
    /// full name.
    pub(crate) fn keyed_laws(&self) -> Vec<(String, Law, Option<EffectKey>)> {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if let ComponentItem::ComponentFunc(f) = item.ty {
                        let declared = self.manifest.law_of(Some(name), function);
                        let law = declared.map_or(Law::Once, |l| l.law);
                        let key = declared
                            .and_then(|l| l.effect_key.as_deref())
                            .and_then(|param| f.params().position(|(p, _)| p == param))
                            .map(|param| EffectKey {
                                param,
                                function: format!("{name}.{function}"),
                            });
                        out.push((format!("{short}.{function}"), law, key.clone()));
                        out.push((format!("{name}.{function}"), law, key));
                    }
                }
            }
        }
        out
    }

    /// Who may call each function [`Hosted::functions`] lists, from the
    /// manifest's `[access]`, under both names a call may use, with the
    /// name the deployment's policy knows it by (`greet.echo`).
    pub(crate) fn access(&self) -> crate::credentials::Access {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                        let who = self.manifest.access_of(Some(name), function);
                        let policy_name = format!("{short}.{function}");
                        out.push((policy_name.clone(), policy_name.clone(), who.clone()));
                        out.push((format!("{name}.{function}"), policy_name, who));
                    }
                }
            }
        }
        let default = self.manifest.access_of(None, "");
        crate::credentials::Access::new(out, default)
    }

    /// The functions [`Hosted::functions`] lists that take or return a
    /// handle other than a callable, such as a session, under both names a
    /// call may use. Such a call runs on the worker its client is
    /// connected to, which holds the client's sessions.
    pub fn pinned(&mut self) -> Vec<String> {
        let callable = ResourceType::host::<Handle>();
        let mut out = Vec::new();
        for name in self.functions() {
            let Ok(func) = self.func(&name) else {
                continue;
            };
            let ty = func.ty(&self.store);
            let session = ty.params().any(|(_, t)| holds_session(&t, callable))
                || ty.results().any(|t| holds_session(&t, callable));
            if session {
                if let Some((interface, function)) = self.resolve(&name) {
                    out.push(format!("{interface}.{function}"));
                }
                out.push(name);
            }
        }
        out
    }

    /// Calls an exported function by name with component values.
    ///
    /// `function` is `interface.function`, where `interface` is either the
    /// short name (`greet`) or the full name (`example:hello/greet@0.1.0`)
    /// of one of the interfaces the manifest declares under `[interfaces]`.
    #[cfg(test)]
    pub async fn call(&mut self, function: &str, args: &[Val]) -> Result<Vec<Val>, HostError> {
        let func = self.func(function)?;
        let mut results = vec![Val::Bool(false); func.ty(&self.store).results().len()];
        func.call_async(&mut self.store, args, &mut results).await?;
        Ok(results)
    }

    /// Calls an exported function by name with NoxDataType values, converted
    /// to and from the function's WIT types: records are maps by field name,
    /// variants are `"case"` or `{"case": payload}`, results are
    /// `{"ok": ..}` or `{"err": ..}`, `option` is `Null` or the value.
    ///
    /// Callables in the result become [`Value::Callable`] entries of the
    /// reply. Other handles, such as sessions, cannot be returned this way:
    /// the worker drops them and the call fails with [`HostError::Types`].
    #[cfg(test)]
    pub async fn call_value(&mut self, function: &str, args: &[Value]) -> Result<Reply, HostError> {
        let worker = super::isolation::Account::Worker;
        self.call_with(function, args, Vec::new(), worker).await
    }

    /// Calls `function` with `args` for the client connection `connection`,
    /// whose sessions the arguments may name and the result keeps, to
    /// start when `told` says so, if given (tests only).
    #[cfg(test)]
    pub(super) async fn call_for(
        &mut self,
        function: &str,
        args: &[Value],
        connection: u64,
        told: Option<Told>,
    ) -> Result<Option<Reply>, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        let args = args.to_vec();
        let worker = super::isolation::Account::Worker;
        self.store
            .run_concurrent(async move |acc| {
                let called = exports.call(
                    acc,
                    function,
                    args,
                    Vec::new(),
                    Some(connection),
                    Context::default(),
                    worker,
                    told,
                );
                called.await
            })
            .await?
    }

    /// [`Hosted::call_value`] with the callables that `args` names by
    /// index, as a call of `account`.
    #[cfg(test)]
    pub(super) async fn call_with(
        &mut self,
        function: &str,
        args: &[Value],
        handles: Vec<Handle>,
        account: super::isolation::Account,
    ) -> Result<Reply, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        let args = args.to_vec();
        self.store
            .run_concurrent(async move |acc| {
                let called = exports.call(
                    acc,
                    function,
                    args,
                    handles,
                    None,
                    Context::default(),
                    account,
                    None,
                );
                called
                    .await
                    .map(|r| r.expect("a call not told to wait runs"))
            })
            .await?
    }

    /// Calls an exported function by name, as [`call_value`](Self::call_value)
    /// does, as a call of its own whose function the host knows, as a
    /// call from the mesh is, so that the host applies the function's law to
    /// what it imports. The worker's mesh must know the laws
    /// ([`Hosted::know_laws`]).
    #[cfg(test)]
    pub async fn call_as(&mut self, function: &str, args: &[Value]) -> Result<Reply, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        let args = args.to_vec();
        let context = Context {
            path: vec![function.to_string()],
            reads: self.mesh.law(function) == Law::ReadOnly,
            ..Context::default()
        };
        self.store
            .run_concurrent(async move |acc| {
                let worker = super::isolation::Account::Worker;
                let called =
                    exports.call(acc, function, args, Vec::new(), None, context, worker, None);
                called
                    .await
                    .map(|r| r.expect("a call not told to wait runs"))
            })
            .await?
    }

    /// Gives the worker's mesh the laws of its functions, as a worker
    /// does when it starts serving.
    #[cfg(test)]
    pub fn know_laws(&mut self) {
        let pinned = self.pinned();
        (self.mesh).set_functions(self.functions(), self.keyed_laws(), pinned);
    }

    /// Reads a callable handle that a call returned. The runtime library holds it
    /// from now on; dropping it gives it back (see [`Hosted::release`]).
    #[cfg(test)]
    pub fn callable(&mut self, value: Val) -> Result<Handle, HostError> {
        take_callable(&mut self.store, value)
    }

    /// Gives back a handle that [`Hosted::callable`] took. Once the runtime library
    /// holds no reference to one of this worker's callables, the worker's
    /// `callables.drop` frees it.
    ///
    /// NoXerve counts the handles it holds, which are those it took from the
    /// worker, those in export tables of its connections, and those it gave
    /// the worker back. Handles the worker made itself and kept are not
    /// counted.
    #[cfg(test)]
    pub async fn release(&mut self, callable: Handle) -> Result<(), HostError> {
        drop(callable);
        self.settle().await
    }

    /// Drops a resource handle (a session, for instance) that a call
    /// returned, which tells the worker that its holder is gone.
    #[cfg(test)]
    pub async fn drop_handle(&mut self, value: Val) -> Result<(), HostError> {
        if let Val::Resource(any) = value {
            any.resource_drop_async(&mut self.store).await?;
        }
        Ok(())
    }

    fn func(&mut self, function: &str) -> Result<Func, HostError> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        exports.func(&mut self.store, function)
    }

    fn resolve<'a>(&self, function: &'a str) -> Option<(String, &'a str)> {
        let exports = Exports {
            instance: self.instance,
            manifest: &self.manifest,
            callables: self.callables,
        };
        exports.resolve(function)
    }
}

/// A call into the component, with its arguments converted.
struct Staged {
    func: Func,
    params: Vec<Val>,
    /// The callables offered with the arguments that the guest does not
    /// take, which come back after the call.
    unused: Vec<ResourceAny>,
    /// Every callable offered with the arguments, owned or borrowed, which
    /// all come back if the call does not start.
    offered: Vec<ResourceAny>,
    /// One slot per result.
    results: Vec<Val>,
    /// The numbers of the sessions the call borrows.
    lent: Vec<u64>,
    /// The numbers of the sessions the call takes, which leave their
    /// connection only once the call is admitted.
    moved: Vec<u64>,
}

/// The results of a call, converted.
struct Lifted {
    value: Value,
    /// Why a result could not be converted, if one could not.
    failed: Option<String>,
    /// Handles in the results that nobody can hold, which are dropped.
    others: Vec<ResourceAny>,
    /// The callables in the results, in order.
    taken: Vec<ResourceAny>,
}

impl Exports<'_> {
    /// Calls an exported function by name with NoxDataType values, as
    /// [`Hosted::call_value`] does, with the callables the arguments refer
    /// to (for parameters of type `callable`), for `context`. With
    /// `sessions`, the number of a client's connection, sessions in the
    /// result are kept for that connection and written `session:<n>`, and
    /// arguments may name them.
    ///
    /// With `told`, the call is admitted once everything that could refuse
    /// it has passed, and starts only when its caller says so. `None` if
    /// its caller dropped it instead, and then it ends unstarted.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn call(
        self,
        acc: &Accessor<WorkerState>,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        sessions: Option<u64>,
        context: Context,
        account: super::isolation::Account,
        told: Option<Told>,
    ) -> Result<Option<Reply>, HostError> {
        let mismatch = |reason: String| HostError::Types {
            function: function.to_string(),
            reason,
        };
        // The room its handles take among the callers' handles, until it
        // ends. A call past it is refused before anything is staged.
        let _room = acc.with(|mut a| {
            super::isolation::StagedRoom::take(&a.get().staging, account, handles.len())
        })?;
        let Staged {
            func,
            params,
            unused,
            offered,
            mut results,
            lent,
            moved,
        } = acc.with(|mut a| self.stage(&mut a, function, &args, handles, sessions))?;
        // The sessions the call borrows stay until it ends, or its task is
        // dropped, even if their connection closes meanwhile.
        let _lent = sessions.map(|c| acc.with(|mut a| Lent::new(&a.get().lends, c, &lent)));
        // Admitted, as nothing is left that could refuse it.
        let go = match told {
            Some(told) => told.admit().await,
            None => true,
        };
        if !go {
            // It never starts, so the guest took none of them, and the
            // sessions it would take stay with their connection.
            acc.with(|mut a| forget_offered(&mut a, offered));
            return Ok(None);
        }
        // The sessions it takes leave their connection now, all of them, or
        // none if one is gone already, as its connection closed or another
        // call took it.
        if let Some(c) = sessions
            && !acc.with(|mut a| take_sessions(&mut a.get().sessions, c, &moved))
        {
            acc.with(|mut a| forget_offered(&mut a, offered));
            return Err(mismatch(
                "a session it takes is no longer on its connection".into(),
            ));
        }
        let inputs: &[Val] = &params;
        let outputs: &mut [Val] = &mut results;
        let started = acc.with(move |mut a| -> Result<_, HostError> {
            let call = func.start_call_concurrent(&mut a, inputs, outputs)?;
            a.get().enter(call.group(), context);
            Ok(call)
        });
        let call = match started {
            Ok(call) => call,
            Err(e) => {
                // The call never started, so the guest took none of them.
                acc.with(|mut a| forget_offered(&mut a, offered));
                return Err(e);
            }
        };
        let called = func.finish_call_concurrent(acc, call).await;
        acc.with(|mut a| forget_offered(&mut a, unused));
        called?;

        let Lifted {
            value,
            failed,
            others,
            taken,
        } = acc.with(|mut a| lift(&mut a, results, sessions));
        for any in others {
            any.resource_drop_concurrent(acc).await?;
        }
        let mut callables = Vec::new();
        for any in taken {
            callables.push(acc.with(|mut a| take_callable(&mut a, Val::Resource(any)))?);
        }
        if let Some(reason) = failed {
            return Err(mismatch(reason));
        }
        Ok(Some(Reply { value, callables }))
    }

    /// Finds `function`, and converts its arguments to its WIT types.
    fn stage(
        self,
        mut store: impl AsContextMut<Data = WorkerState>,
        function: &str,
        args: &[Value],
        handles: Vec<Handle>,
        sessions: Option<u64>,
    ) -> Result<Staged, HostError> {
        let mut store = store.as_context_mut();
        let func = self.func(&mut store, function)?;
        let mismatch = |reason: String| HostError::Types {
            function: function.to_string(),
            reason,
        };
        let ty = func.ty(&store);
        if ty.params().len() != args.len() {
            let names: Vec<_> = ty.params().map(|(name, _)| name).collect();
            return Err(mismatch(format!(
                "takes {} argument(s) ({}), got {}",
                names.len(),
                names.join(", "),
                args.len()
            )));
        }

        // The callables in the arguments, as handles the guest can take.
        let callable_type = ResourceType::host::<Handle>();
        // All of them go into the guest's resource table, or none.
        let pushed = super::isolation::push_all(&mut store.data_mut().table, handles)
            .map_err(|_| HostError::Busy("the worker's resource table is full".into()))?;
        let mut offered: Vec<Option<ResourceAny>> = Vec::with_capacity(pushed.len());
        let mut failed: Option<wasmtime::Error> = None;
        for r in pushed {
            if failed.is_some() {
                let _ = store.data_mut().table.delete(r);
                continue;
            }
            let rep = r.rep();
            match ResourceAny::try_from_resource(r, &mut store) {
                Ok(any) => offered.push(Some(any)),
                Err(e) => {
                    failed = Some(e);
                    let _ = store
                        .data_mut()
                        .table
                        .delete(Resource::<Handle>::new_own(rep));
                }
            }
        }
        if let Some(e) = failed {
            forget_offered(&mut store, offered.into_iter().flatten().collect());
            return Err(e.into());
        }
        // Every callable offered. An owned one leaves its slot when its
        // argument takes it, so this is what comes back if a later argument
        // does not convert or the call does not start.
        let all: Vec<ResourceAny> = offered.iter().flatten().copied().collect();
        let mut moved_sessions: Vec<u64> = Vec::new();
        let mut lent_sessions: Vec<u64> = Vec::new();
        let table = sessions.and_then(|c| store.data().sessions.get(&c));
        let converted = ty
            .params()
            .zip(args)
            .map(|((name, t), v)| {
                let mut resource = |v: &Value, t: &Type| -> Result<Val, String> {
                    let (rt, owned) = match t {
                        Type::Own(rt) => (*rt, true),
                        Type::Borrow(rt) => (*rt, false),
                        _ => return Err("not a handle".into()),
                    };
                    match v {
                        Value::Callable(i) if rt == callable_type => {
                            let slot = offered
                                .get_mut(i.0 as usize)
                                .ok_or_else(|| format!("no callable {}", i.0))?;
                            let any =
                                slot.ok_or_else(|| format!("callable {} passed twice", i.0))?;
                            // A borrowed callable stays offered, and comes
                            // back after the call.
                            if owned {
                                *slot = None;
                            }
                            Ok(Val::Resource(any))
                        }
                        Value::Text(s) if s.starts_with(SESSION) => {
                            let n: u64 = s[SESSION.len()..]
                                .parse()
                                .map_err(|_| format!("not a session: {s}"))?;
                            let any = table
                                .and_then(|t| t.get(&n))
                                .copied()
                                .ok_or_else(|| format!("no {s} on this connection"))?;
                            if owned {
                                moved_sessions.push(n);
                            } else {
                                lent_sessions.push(n);
                            }
                            Ok(Val::Resource(any))
                        }
                        _ => Err(
                            "expected a handle: a callable, or a session as `session:<n>`".into(),
                        ),
                    }
                };
                crate::values::to_val(v, &t, &mut resource)
                    .map_err(|e| mismatch(format!("`{name}`: {e}")))
            })
            .collect::<Result<Vec<_>, _>>();
        // Callables the guest did not take (or only borrowed) come back.
        let unused: Vec<ResourceAny> = offered.into_iter().flatten().collect();
        let params = match converted {
            Ok(p) => p,
            Err(e) => {
                forget_offered(&mut store, all);
                return Err(e);
            }
        };
        let results = vec![Val::Bool(false); ty.results().len()];
        Ok(Staged {
            func,
            params,
            unused,
            offered: all,
            results,
            lent: lent_sessions,
            moved: moved_sessions,
        })
    }

    /// Invokes the worker's callable `local_id` with `args`, for
    /// `context`. At level 2 the invocation is a task of its own, which
    /// gives up the store whenever it waits.
    pub(super) async fn invoke(
        self,
        acc: &Accessor<WorkerState>,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
        context: Context,
        invoker: super::isolation::Account,
    ) -> Result<Result<Reply, Failure>, HostError> {
        // The room its handles take among the callers' handles, until it
        // ends, as for a call.
        let _room = acc.with(|mut a| {
            super::isolation::StagedRoom::take(&a.get().staging, invoker, handles.len())
        })?;
        // A callable of an instance that ended is gone.
        let generation = acc.with(|mut a| a.get().generation);
        let Some(local_id) = super::renew::local_of(generation, local_id) else {
            return Ok(Err(Failure::new(FailureKind::NotFound, super::renew::GONE)));
        };
        if self.callables == CALLABLES[0] {
            self.invoke_async(acc, local_id, args, handles, context)
                .await
        } else {
            self.invoke_sync(acc, local_id, args, handles, context)
                .await
        }
    }

    /// [`Exports::invoke`] through level 2's async `callables.invoke`.
    async fn invoke_async(
        self,
        acc: &Accessor<WorkerState>,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
        context: Context,
    ) -> Result<Result<Reply, Failure>, HostError> {
        type Invoke = (u64, WitValue);
        type Invoked = (Result<WitValue, CallFailure>,);
        let (func, call) = acc.with(|mut a| -> Result<_, HostError> {
            let func = self.typed::<Invoke, Invoked>(&mut a, CALLABLES[0], "invoke")?;
            let args = a.get().give_value(args, handles).map_err(table_full)?;
            let call = func.start_call_concurrent(&mut a, (local_id, args))?;
            a.get().enter(call.group(), context);
            Ok((func, call))
        })?;
        let (reply,) = func.finish_call_concurrent(acc, call).await?;
        let v = match reply {
            Ok(v) => v,
            Err(e) => return Ok(Err(Failure::from(e).of_run())),
        };
        Ok(match acc.with(|mut a| a.get().take_value(v))? {
            Ok((value, callables)) => Ok(Reply { value, callables }),
            Err(e) => Err(e.into()),
        })
    }

    /// [`Exports::invoke`] through level 1's `callables.invoke`, which
    /// holds the store until it returns.
    async fn invoke_sync(
        self,
        acc: &Accessor<WorkerState>,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
        context: Context,
    ) -> Result<Result<Reply, Failure>, HostError> {
        type Invoke = (u64, WitPayload);
        type Invoked = (Result<WitPayload, CallError>,);
        let (func, call) = acc.with(|mut a| -> Result<_, HostError> {
            let func = self.typed::<Invoke, Invoked>(&mut a, CALLABLES[1], "invoke")?;
            let args = a.get().give(args, handles).map_err(table_full)?;
            let call = func.start_call_concurrent(&mut a, (local_id, args))?;
            a.get().enter(call.group(), context);
            Ok((func, call))
        })?;
        let (reply,) = func.finish_call_concurrent(acc, call).await?;
        let p = match reply {
            Ok(p) => p,
            Err(e) => return Ok(Err(e.into())),
        };
        Ok(match acc.with(|mut a| a.get().take(p))? {
            Ok((value, callables)) => Ok(Reply { value, callables }),
            Err(e) => Err(e.into()),
        })
    }

    /// The function `function` of the interface `interface`, as `P` and
    /// `R` type it.
    pub(super) fn typed<P, R>(
        self,
        mut store: impl AsContextMut,
        interface: &str,
        function: &str,
    ) -> Result<TypedFunc<P, R>, HostError>
    where
        P: ComponentNamedList + Lower,
        R: ComponentNamedList + Lift,
    {
        let missing = || HostError::NoSuchFunction(format!("{interface}#{function}"));
        let iface = self
            .instance
            .get_export_index(&mut store, None, interface)
            .ok_or_else(missing)?;
        let index = self
            .instance
            .get_export_index(&mut store, Some(&iface), function)
            .ok_or_else(missing)?;
        Ok(self.instance.get_typed_func::<P, R>(&mut store, index)?)
    }

    /// The exported function that `function` names, as [`Hosted::call`]
    /// reads it.
    pub(super) fn func(
        self,
        mut store: impl AsContextMut,
        function: &str,
    ) -> Result<Func, HostError> {
        let (interface, name) = self
            .resolve(function)
            .ok_or_else(|| HostError::NoSuchFunction(function.into()))?;
        let missing = || HostError::NoSuchFunction(function.to_string());
        let iface = self
            .instance
            .get_export_index(&mut store, None, &interface)
            .ok_or_else(missing)?;
        let index = self
            .instance
            .get_export_index(&mut store, Some(&iface), name)
            .ok_or_else(missing)?;
        self.instance
            .get_func(&mut store, index)
            .ok_or_else(missing)
    }

    fn resolve(self, function: &str) -> Option<(String, &str)> {
        let exports = &self.manifest.interfaces.exports;
        if let Some(full) = exports.iter().find(|e| {
            function.len() > e.len()
                && function.starts_with(e.as_str())
                && function.as_bytes()[e.len()] == b'.'
        }) {
            return Some((full.clone(), &function[full.len() + 1..]));
        }
        let (short, name) = function.split_once('.')?;
        let full = exports.iter().find(|e| short_name(e) == short)?;
        Some((full.clone(), name))
    }
}

/// Converts the results of a call. Sessions in them are kept for the
/// client connection `sessions`, if the call came from one.
fn lift(
    mut store: impl AsContextMut<Data = WorkerState>,
    results: Vec<Val>,
    sessions: Option<u64>,
) -> Lifted {
    let mut store = store.as_context_mut();
    let state = store.data_mut();
    let callable_type = ResourceType::host::<Handle>();
    let mut others: Vec<ResourceAny> = Vec::new();
    let mut kept: Vec<ResourceAny> = Vec::new();
    let mut taken: Vec<ResourceAny> = Vec::new();
    let mut value = Value::Null;
    let mut failed = None;
    let next_session = &mut state.next_session;
    for result in results {
        let converted = crate::values::from_val(result, &mut |any| {
            if any.ty() == callable_type {
                taken.push(any);
                Ok(Value::Callable(noxerve_datatype::CallableIndex(
                    (taken.len() - 1) as u32,
                )))
            } else if sessions.is_some() {
                *next_session += 1;
                kept.push(any);
                Ok(Value::Text(format!("{SESSION}{next_session}")))
            } else {
                others.push(any);
                Err(
                    "returns a session, which only a client connected to this worker \
                     can hold"
                        .into(),
                )
            }
        });
        match converted {
            Ok(v) => value = v,
            Err(e) => failed = Some(e),
        }
    }
    if let Some(c) = sessions {
        let first = state.next_session + 1 - kept.len() as u64;
        let table = state.sessions.entry(c).or_default();
        for (i, any) in kept.into_iter().enumerate() {
            table.insert(first + i as u64, any);
        }
    }
    Lifted {
        value,
        failed,
        others,
        taken,
    }
}

/// Takes the sessions `moved` from the table of connection `c`, if all of
/// them are there; else takes none. Whether it took them.
fn take_sessions(
    tables: &mut std::collections::BTreeMap<u64, std::collections::BTreeMap<u64, ResourceAny>>,
    c: u64,
    moved: &[u64],
) -> bool {
    if moved.is_empty() {
        return true;
    }
    let Some(table) = tables.get_mut(&c) else {
        return false;
    };
    if !moved.iter().all(|n| table.contains_key(n)) {
        return false;
    }
    for n in moved {
        table.remove(n);
    }
    true
}

/// Takes back the callable handles offered to the guest that it did not
/// keep.
fn forget_offered(mut store: impl AsContextMut<Data = WorkerState>, unused: Vec<ResourceAny>) {
    let mut store = store.as_context_mut();
    for any in unused {
        if let Ok(r) = any.try_into_resource::<Handle>(&mut store) {
            let _ = store.data_mut().table.delete(r);
        }
    }
}

/// Reads a callable handle that a call returned. NoXerve holds it from
/// now on.
fn take_callable(
    mut store: impl AsContextMut<Data = WorkerState>,
    value: Val,
) -> Result<Handle, HostError> {
    let Val::Resource(any) = value else {
        return Err(HostError::Wasm(wasmtime::format_err!(
            "not a resource: {value:?}"
        )));
    };
    let mut store = store.as_context_mut();
    let handle: Resource<Handle> = any.try_into_resource(&mut store)?;
    let state = store.data_mut();
    let handle = state
        .table
        .delete(handle)
        .map_err(|e| HostError::Wasm(e.into()))?;
    Ok(handle.counted(state.mesh.counts()))
}

/// Whether a value of type `t` holds a handle other than a `callable`.
fn holds_session(t: &Type, callable: ResourceType) -> bool {
    match t {
        Type::Own(r) | Type::Borrow(r) => *r != callable,
        Type::List(l) => holds_session(&l.ty(), callable),
        Type::FixedLengthList(l) => holds_session(&l.ty(), callable),
        Type::Map(m) => holds_session(&m.key(), callable) || holds_session(&m.value(), callable),
        Type::Record(r) => r.fields().any(|f| holds_session(&f.ty, callable)),
        Type::Tuple(t) => t.types().any(|t| holds_session(&t, callable)),
        Type::Variant(v) => v
            .cases()
            .any(|c| c.ty.as_ref().is_some_and(|t| holds_session(t, callable))),
        Type::Option(o) => holds_session(&o.ty(), callable),
        Type::Result(r) => {
            r.ok().is_some_and(|t| holds_session(&t, callable))
                || r.err().is_some_and(|t| holds_session(&t, callable))
        }
        Type::Future(_) | Type::Stream(_) => true,
        _ => false,
    }
}
