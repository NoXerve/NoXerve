//! The `dynamic` import: describing services, calling them by name, and
//! sessions.

use noxerve_datatype::Value;
use wasmtime::component::Resource;

use super::{Called, SessionRef, denied, error_text};
use crate::host::bindings::platform::dynamic;
use crate::host::{SESSION, WitError, WitPayload, WorkerState};

impl dynamic::Host for WorkerState {
    async fn services(&mut self) -> wasmtime::Result<Result<Vec<dynamic::ServiceInfo>, WitError>> {
        if self.kernel.is_none() {
            return Ok(Err(denied()));
        }
        if let Err(e) = self.refresh().await {
            return Ok(Err(e));
        }
        Ok(self.entries().await.map(|entries| {
            entries
                .into_iter()
                .map(|e| dynamic::ServiceInfo {
                    id: e.id,
                    version: e.version,
                    digest: e.digest,
                    exports: e.exports,
                    kernel: e.kernel,
                })
                .collect()
        }))
    }

    async fn describe(
        &mut self,
        service_id: String,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let entry = match self.entry(&service_id).await {
            Ok(e) => e,
            Err(e) => return Ok(Err(e)),
        };
        match self.description(&entry).await {
            Ok(d) => Ok(Ok(self.give(&d.to_value(), Vec::new())?)),
            Err(e) => Ok(Err(e)),
        }
    }

    async fn call(
        &mut self,
        service_id: String,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<dynamic::Returned, WitError>> {
        let (args, handles) = match self.take_arguments(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        match self
            .call_service(&service_id, &function, args, handles)
            .await
        {
            Ok(called) => Ok(self.returned(called).map(|(r, _)| r)),
            Err(e) => Ok(Err(e)),
        }
    }
}

impl dynamic::HostSession for WorkerState {
    async fn open(
        &mut self,
        service_id: String,
        resource: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<Resource<SessionRef>, WitError>> {
        let (args, handles) = match self.take_arguments(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        let Some((interface, name)) = resource.rsplit_once('.') else {
            return Ok(Err(WitError::Invalid(format!(
                "name the session as `interface.resource`, not `{resource}`"
            ))));
        };
        let function = format!("{interface}.[constructor]{name}");
        let called = match self
            .call_service(&service_id, &function, args, handles)
            .await
        {
            Ok(called) => called,
            Err(e) => return Ok(Err(e)),
        };
        let (returned, value) = match self.returned(called) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        // A constructor's result holds no callables; give back any.
        for c in returned.value.callables {
            self.table.delete(c)?;
        }
        let mut sessions = returned.sessions;
        let opened = match &value {
            Value::Text(t) if t == &format!("{SESSION}0") => Ok(()),
            Value::Map(m) if m.get("ok") == Some(&Value::Text(format!("{SESSION}0"))) => Ok(()),
            Value::Map(m) if m.len() == 1 && m.contains_key("err") => {
                Err(WitError::Remote(error_text(&m["err"])))
            }
            _ => Err(WitError::Invalid(format!(
                "{function} of {service_id} did not return a session"
            ))),
        };
        if let Err(e) = opened {
            for s in sessions {
                self.table.delete(s)?;
            }
            return Ok(Err(e));
        }
        let first = sessions.remove(0);
        for s in sessions {
            self.table.delete(s)?;
        }
        Ok(Ok(first))
    }

    async fn call(
        &mut self,
        session: Resource<SessionRef>,
        method: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<dynamic::Returned, WitError>> {
        let (args, handles) = match self.take_arguments(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        let s = self.table.get(&session)?;
        let (link, number, service, digest) = (
            s.link.clone(),
            s.number,
            s.service.clone(),
            s.digest.clone(),
        );
        let function = format!("{}.[method]{}.{method}", s.interface, s.resource);
        let Some(description) = self
            .kernel
            .as_ref()
            .and_then(|k| k.descriptions.get(&digest).cloned())
        else {
            return Ok(Err(denied()));
        };
        let Some((_, info)) = description.function(&function) else {
            return Ok(Err(WitError::NotFound(format!(
                "the session has no method {method} in {service}"
            ))));
        };
        if let Err(f) = self.may_call(&function, info.law) {
            return Ok(Err(f.into()));
        }
        let result = info.result.clone();
        let mut all = vec![Value::Text(format!("{SESSION}{number}"))];
        all.extend(args);
        // The session lives on that worker only: one send, whatever the law.
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let presenting = match self.on_behalf(Some(&service)) {
            Ok(presenting) => presenting,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, _) = self.begin(&function, &all);
        let answer = link
            .call_any(
                &function,
                all,
                handles,
                presenting.as_ref(),
                deadline,
                Some(&pedigree),
            )
            .await;
        Ok(match answer {
            Ok((value, handles)) => self
                .returned(Called {
                    value,
                    handles,
                    description,
                    result,
                    link,
                })
                .map(|(r, _)| r),
            Err(f) => Err(f.into()),
        })
    }

    async fn drop(&mut self, session: Resource<SessionRef>) -> wasmtime::Result<()> {
        // Dropping the reference closes the session on its worker.
        self.table.delete(session)?;
        Ok(())
    }
}
