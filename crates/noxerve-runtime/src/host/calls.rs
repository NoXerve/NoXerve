//! Calls into the component: its exports by name, its laws and access
//! rules, and the callables that go in and come out.

use noxerve_datatype::Value;
use noxerve_pkg::Law;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Func, Resource, ResourceAny, ResourceType, Type, Val};

use super::{CallError, HostError, Hosted, Reply, SESSION, short_name};
use crate::callables::Handle;
use crate::effects::EffectKey;

impl Hosted {
    /// Invokes one of this worker's callables, as if a holder of the
    /// handle had called it.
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
    pub async fn invoke_with(
        &mut self,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
    ) -> Result<Result<Reply, CallError>, HostError> {
        let args = self.store.data_mut().give(args, handles)?;
        let reply = self
            .bindings
            .noxerve_platform_callables()
            .call_invoke(&mut self.store, local_id, &args)
            .await?;
        match reply {
            Ok(p) => match self.store.data_mut().take(p)? {
                Ok((value, callables)) => Ok(Ok(Reply { value, callables })),
                Err(e) => Ok(Err(e)),
            },
            Err(e) => Ok(Err(e)),
        }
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
        self.call_with(function, args.to_vec(), Vec::new(), None)
            .await
    }

    /// [`Hosted::call_value`], with the callables the arguments refer to
    /// (for parameters of type `callable`). With `sessions`, the number of
    /// a client's connection, sessions in the result are kept for that
    /// connection and written `session:<n>`, and arguments may name them.
    pub async fn call_with(
        &mut self,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        sessions: Option<u64>,
    ) -> Result<Reply, HostError> {
        let func = self.func(function)?;
        let mismatch = |reason: String| HostError::Types {
            function: function.to_string(),
            reason,
        };
        let ty = func.ty(&self.store);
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
        let mut offered: Vec<Option<ResourceAny>> = Vec::new();
        for handle in handles {
            let r = self
                .store
                .data_mut()
                .table
                .push(handle)
                .map_err(|e| HostError::Wasm(e.into()))?;
            offered.push(Some(ResourceAny::try_from_resource(r, &mut self.store)?));
        }
        let mut moved_sessions: Vec<u64> = Vec::new();
        let table = sessions.and_then(|c| self.sessions.get(&c));
        let converted = ty
            .params()
            .zip(&args)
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
                for any in unused {
                    self.forget_offered(any)?;
                }
                return Err(e);
            }
        };
        if let Some(c) = sessions {
            for n in moved_sessions {
                if let Some(t) = self.sessions.get_mut(&c) {
                    t.remove(&n);
                }
            }
        }
        let mut results = vec![Val::Bool(false); ty.results().len()];
        let called = func
            .call_async(&mut self.store, &params, &mut results)
            .await;
        for any in unused {
            self.forget_offered(any)?;
        }
        called?;

        let mut callables = Vec::new();
        let mut others: Vec<ResourceAny> = Vec::new();
        let mut kept: Vec<ResourceAny> = Vec::new();
        let mut taken: Vec<ResourceAny> = Vec::new();
        let mut value = Value::Null;
        let mut failed = None;
        let next_session = &mut self.next_session;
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
        for any in others {
            any.resource_drop_async(&mut self.store).await?;
        }
        if let Some(c) = sessions {
            let first = self.next_session + 1 - kept.len() as u64;
            let table = self.sessions.entry(c).or_default();
            for (i, any) in kept.into_iter().enumerate() {
                table.insert(first + i as u64, any);
            }
        }
        for any in taken {
            callables.push(self.callable(Val::Resource(any))?);
        }
        if let Some(reason) = failed {
            return Err(mismatch(reason));
        }
        Ok(Reply { value, callables })
    }

    /// Takes back a callable handle offered to the guest that it did not
    /// keep.
    fn forget_offered(&mut self, any: ResourceAny) -> Result<(), HostError> {
        if let Ok(r) = any.try_into_resource::<Handle>(&mut self.store) {
            let _ = self.store.data_mut().table.delete(r);
        }
        Ok(())
    }

    /// Reads a callable handle that a call returned. The runtime library holds it
    /// from now on; dropping it gives it back (see [`Hosted::release`]).
    pub fn callable(&mut self, value: Val) -> Result<Handle, HostError> {
        let Val::Resource(any) = value else {
            return Err(HostError::Wasm(wasmtime::format_err!(
                "not a resource: {value:?}"
            )));
        };
        let handle: Resource<Handle> = any.try_into_resource(&mut self.store)?;
        let handle = self
            .store
            .data_mut()
            .table
            .delete(handle)
            .map_err(|e| HostError::Wasm(e.into()))?;
        Ok(handle.counted(self.mesh.counts()))
    }

    /// Gives back a handle that [`Hosted::callable`] took. Once the runtime library
    /// holds no reference to one of this worker's callables, the worker's
    /// `callables.drop` frees it.
    ///
    /// The runtime library counts the handles it holds: those it took from the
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
        let (interface, name) = self
            .resolve(function)
            .ok_or_else(|| HostError::NoSuchFunction(function.into()))?;
        let missing = || HostError::NoSuchFunction(function.to_string());
        let iface = self
            .instance
            .get_export_index(&mut self.store, None, &interface)
            .ok_or_else(missing)?;
        let index = self
            .instance
            .get_export_index(&mut self.store, Some(&iface), name)
            .ok_or_else(missing)?;
        self.instance
            .get_func(&mut self.store, index)
            .ok_or_else(missing)
    }

    fn resolve<'a>(&self, function: &'a str) -> Option<(String, &'a str)> {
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
