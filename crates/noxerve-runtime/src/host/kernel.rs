//! The kernel interfaces of a hosted component that its host program
//! granted kernel mode (see [`crate::kernel`]): `dynamic`, which describes
//! and calls any service of the deployment by name, and `manage`, which
//! calls the deployment's service manager.
//!
//! A call to another service goes, as a call frame with the `any` flag, to
//! one of the service's workers that the directory lists, over a link this
//! worker opens to it; that worker runs it, or passes it to the worker of
//! its group it chooses by load. Callables in the arguments are lent on
//! that link, and those in the result borrowed from it, so they work across
//! services as within one. Sessions stay on the link that opened them.
//!
//! A call is sent again, to the next worker, only when it never left (the
//! link did not open), or when the callee's law for the function, from the
//! service's description or from the `manage` contract, allows it; at most
//! [`SENDS`] times in all.
//!
//! A call made while the component runs a call for a caller presents that
//! caller's credential, narrowed to calls, to the service called, and to
//! this worker's peer ID: the component acts as its caller, never as
//! itself, and the copy it presents is good for nothing else. The copy for
//! the service manager also allows the action `manage`, which the manager
//! checks for its caller. A credential that cannot be narrowed is not
//! presented, and the call is refused. A call made for no caller presents
//! no credential.

use std::collections::BTreeMap;
use std::sync::Arc;

use noxerve_credential::{
    Action, Credential, MAX_BLOCKS, MAX_CREDENTIAL_SIZE, Restrictions, Target,
};
use noxerve_datatype::Value;
use noxerve_pkg::Law;
use noxerve_pkg::describe::{Description, Ty, TypeKind};
use wasmtime::component::Resource;

use super::bindings::noxerve::platform::{dynamic, manage};
use super::{SESSION, WitError, WitPayload, WorkerState, arguments};
use crate::callables::Handle;
use crate::credentials::Presenting;
use crate::driver::Deadline;
use crate::kernel::{Kernel, ServiceEntry, Source};
use crate::manage as contract;
use crate::mesh::{Answer, Link, Mesh};
use crate::pedigree::Pedigree;
use crate::wire::{DESCRIBE, DROP_SESSION, Failure, FailureKind};
use noxerve_placement::draw::{self, Purpose};

/// The most times one call is sent, each time to another worker: as for
/// calls between the workers of a group (protocol.md, section 9.3).
const SENDS: usize = 3;

/// The most narrowed copies of its callers' credentials a worker keeps.
const NARROWED: usize = 256;

/// What a component in kernel mode keeps: where the deployment's services
/// are, and what they export.
pub(crate) struct KernelState {
    source: Source,
    /// The deployment's services, as the source last listed them.
    entries: Option<Vec<ServiceEntry>>,
    /// Service descriptions, by package digest.
    descriptions: BTreeMap<String, Arc<Description>>,
    /// The callers' credentials, narrowed for one service (or for the
    /// service manager, `None`): by credential id and service.
    narrowed: BTreeMap<Narrowed, Arc<[u8]>>,
}

/// A caller's credential id, and the service its copy is narrowed to.
type Narrowed = (Vec<u8>, Option<String>);

impl KernelState {
    pub(crate) fn new(grant: Kernel) -> Self {
        KernelState {
            source: grant.source,
            entries: None,
            descriptions: BTreeMap::new(),
            narrowed: BTreeMap::new(),
        }
    }
}

/// A `dynamic.session` handle: a session that a worker of another service
/// holds for this worker, on the link this worker opened to it.
pub struct SessionRef {
    link: Arc<Link>,
    /// Its number on that link: it is `session:<number>` there.
    number: u64,
    /// The service, and the digest of the package whose description types
    /// the session's methods.
    service: String,
    digest: String,
    /// The interface that defines the session's resource, by its full name,
    /// and the resource's name.
    interface: String,
    resource: String,
}

impl std::fmt::Debug for SessionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRef")
            .field("service", &self.service)
            .field("resource", &self.resource)
            .field("number", &self.number)
            .finish_non_exhaustive()
    }
}

impl Drop for SessionRef {
    fn drop(&mut self) {
        // Close it on its worker. The worker also closes it when the link
        // closes, so the answer does not matter.
        let link = self.link.clone();
        let args = vec![Value::Text(format!("{SESSION}{}", self.number))];
        if link.is_closed() {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let deadline = link.driver.deadline(crate::mesh::CALL_DEADLINE);
                let _ = link
                    .call_any(DROP_SESSION, args, Vec::new(), None, deadline, None)
                    .await;
            });
        }
    }
}

fn failure(kind: FailureKind, message: impl Into<String>) -> Failure {
    Failure::new(kind, message)
}

fn denied() -> WitError {
    WitError::Denied("this worker's host did not grant it kernel mode".into())
}

/// Sends `function` to one of the workers at `addrs` and waits for the
/// answer, by `deadline`. A worker whose link does not open is skipped,
/// since nothing was sent to it; a call that was sent is sent again, to
/// the next worker, only if the callee's function may repeat (its law
/// allows it, or it names an effect key) and it failed with
/// `unavailable` or `timeout`. Returns the answer, the link that gave it,
/// and how many times the call was sent. The callables in `handles` go
/// with the call; they stay there if it was never sent.
#[allow(clippy::too_many_arguments)]
async fn send(
    mesh: &Arc<Mesh>,
    addrs: &[String],
    function: &str,
    args: Vec<Value>,
    handles: &mut Option<Vec<Handle>>,
    presenting: Option<&Presenting>,
    may_repeat: bool,
    deadline: Deadline,
    pedigree: &Pedigree,
) -> (Answer, Option<Arc<Link>>, usize) {
    let mut order: Vec<&String> = addrs.iter().collect();
    // Spread callers over the workers: start at one drawn at the call's
    // request id, so that every attempt of the call keeps its order.
    if !order.is_empty() {
        let x = draw::draw(mesh.draw_key(), &pedigree.request, Purpose::RetryOrder, 0);
        let start = draw::index(x, order.len());
        order.rotate_left(start);
    }
    let mut sent = 0;
    let mut last = Err(failure(
        FailureKind::Unavailable,
        "no worker of the service is listed",
    ));
    for (i, addr) in order.iter().enumerate() {
        if mesh.driver.passed(deadline) {
            return (
                Err(failure(FailureKind::Timeout, "the deadline passed")),
                None,
                sent,
            );
        }
        let link = match mesh.dial(addr).await {
            Ok(link) => link,
            Err(f) => {
                last = Err(f);
                continue;
            }
        };
        let more = may_repeat && sent + 1 < SENDS && i + 1 < order.len();
        // Callables go with the last attempt; the others pass copies.
        let these = if more {
            handles
                .as_ref()
                .map(|h| h.iter().map(Handle::duplicate).collect())
        } else {
            handles.take()
        }
        .unwrap_or_default();
        let answer = link
            .call_any(
                function,
                args.clone(),
                these,
                presenting,
                deadline,
                Some(pedigree),
            )
            .await;
        sent += 1;
        match answer {
            Err(f) if more && f.is_retryable() => last = Err(f),
            other => return (other, Some(link), sent),
        }
    }
    (last, None, sent)
}

/// Finds the sessions in a value of type `ty`, the result of a function
/// of `description`: each `session:<n>` where the type holds a handle to a
/// resource. Writes each as `session:<i>`, its position in `found`, which
/// holds its number on the link and its resource (`interface#name`).
fn sessions_in(
    value: &mut Value,
    ty: &Ty,
    description: &Description,
    found: &mut Vec<(u64, String)>,
) {
    match (ty, value) {
        (Ty::Own(resource) | Ty::Borrow(resource), value) => {
            if let Value::Text(t) = value
                && let Some(n) = t.strip_prefix(SESSION).and_then(|n| n.parse().ok())
            {
                found.push((n, resource.clone()));
                *t = format!("{SESSION}{}", found.len() - 1);
            }
        }
        (Ty::List(t) | Ty::FixedList(t, _), Value::List(items)) => {
            for item in items {
                sessions_in(item, t, description, found);
            }
        }
        (Ty::Map(_, v), Value::Map(entries)) => {
            for item in entries.values_mut() {
                sessions_in(item, v, description, found);
            }
        }
        (Ty::Map(k, v), Value::List(pairs)) => {
            for pair in pairs {
                if let Value::List(kv) = pair
                    && let [key, val] = &mut kv[..]
                {
                    sessions_in(key, k, description, found);
                    sessions_in(val, v, description, found);
                }
            }
        }
        (Ty::Tuple(types), Value::List(items)) => {
            for (t, item) in types.iter().zip(items) {
                sessions_in(item, t, description, found);
            }
        }
        (Ty::Option(_), Value::Null) => {}
        (Ty::Option(t), value) => sessions_in(value, t, description, found),
        (Ty::Result(ok, err), Value::Map(entries)) => {
            for (side, t) in [("ok", ok), ("err", err)] {
                if let (Some(t), Some(v)) = (t, entries.get_mut(side)) {
                    sessions_in(v, t, description, found);
                }
            }
        }
        (Ty::Named(name), value) => match description.types.get(name).map(|t| &t.kind) {
            Some(TypeKind::Record(fields)) => {
                if let Value::Map(entries) = value {
                    for (field, t) in fields {
                        if let Some(v) = entries.get_mut(field) {
                            sessions_in(v, t, description, found);
                        }
                    }
                }
            }
            Some(TypeKind::Variant(cases)) => {
                if let Value::Map(entries) = value {
                    for (case, t) in cases {
                        if let (Some(t), Some(v)) = (t, entries.get_mut(case)) {
                            sessions_in(v, t, description, found);
                        }
                    }
                }
            }
            Some(TypeKind::Alias(t)) => sessions_in(value, t, description, found),
            _ => {}
        },
        _ => {}
    }
}

/// A call's arguments, one value per parameter, and their callables.
type Arguments = (Vec<Value>, Vec<Handle>);

/// What a call to another service returned, before the guest sees it.
struct Called {
    value: Value,
    handles: Vec<Handle>,
    /// The callee's description, and the function's result type in it.
    description: Arc<Description>,
    result: Option<Ty>,
    /// The link that answered, which holds the sessions in the result.
    link: Arc<Link>,
}

/// `example:hello/greet@0.1.0#session` gives the interface and `session`.
fn split_resource(resource: &str) -> (&str, &str) {
    resource.rsplit_once('#').unwrap_or(("", resource))
}

/// The text of an application error, for `remote`.
fn error_text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        other => format!("{other:?}"),
    }
}

/// The copy of `credential` that the worker with peer ID `me` presents to
/// `service` (`None`: to the service manager).
fn narrowed(credential: &[u8], service: Option<&str>, me: [u8; 32]) -> Result<Arc<[u8]>, WitError> {
    let refused = |why: String| {
        WitError::Denied(format!(
            "the caller's credential cannot be narrowed for this call: {why}"
        ))
    };
    let mut narrower = Restrictions::none().peers([me]);
    narrower = match service {
        Some(service) => narrower
            .actions([Action::Call])
            .targets([Target::parse(service).map_err(|e| refused(e.to_string()))?]),
        None => narrower.actions([Action::Call, Action::Manage]),
    };
    let credential = Credential::from_bytes(credential).map_err(|e| refused(e.to_string()))?;
    if credential.blocks() >= MAX_BLOCKS {
        return Err(refused(format!("it already has {MAX_BLOCKS} blocks")));
    }
    let copy = credential
        .attenuate(&narrower)
        .map_err(|e| refused(e.to_string()))?
        .to_bytes();
    if copy.len() > MAX_CREDENTIAL_SIZE {
        return Err(refused(format!(
            "the copy is larger than {MAX_CREDENTIAL_SIZE} bytes"
        )));
    }
    Ok(copy.into())
}

impl WorkerState {
    fn kernel(&mut self) -> Result<&mut KernelState, WitError> {
        self.kernel.as_mut().ok_or_else(denied)
    }

    /// What a call to `service` (`None`: to the service manager) presents
    /// for the caller of the call this worker runs: the caller's
    /// credential, narrowed to calls, to that service, and to this worker's
    /// peer ID. The copy for the service manager names no service, and also
    /// allows the action `manage`: the manager decides which services its
    /// caller manages. Nothing for a call made for no caller.
    ///
    /// A credential that cannot be narrowed (it has as many blocks as a
    /// credential may) is refused: presented as it is, any worker that
    /// received it could act as the caller.
    fn on_behalf(&mut self, service: Option<&str>) -> Result<Option<Presenting>, WitError> {
        let Some(caller) = self.caller.clone() else {
            return Ok(None);
        };
        let me = self.mesh.peer_id();
        let kernel = self.kernel()?;
        let key = (caller.id.0.clone(), service.map(str::to_owned));
        if let Some(bytes) = kernel.narrowed.get(&key) {
            return Ok(Some(Presenting {
                bytes: bytes.clone(),
                peer: Some(me),
            }));
        }
        let bytes = narrowed(caller.credential(), service, me.0)?;
        if kernel.narrowed.len() >= NARROWED {
            kernel.narrowed.clear();
        }
        kernel.narrowed.insert(key, bytes.clone());
        Ok(Some(Presenting {
            bytes,
            peer: Some(me),
        }))
    }

    /// Lists the deployment's services again, from the grant's source.
    async fn refresh(&mut self) -> Result<(), WitError> {
        let source = self.kernel()?.source.clone();
        let entries = match source {
            Source::Directory(directory) => directory.services().await.map_err(WitError::from)?,
            Source::Manager(_) => {
                let deployment = self.read_status().await?;
                deployment
                    .services
                    .iter()
                    .map(|s| ServiceEntry {
                        id: s.id.clone(),
                        version: s.version.clone(),
                        digest: s.digest.clone(),
                        exports: s.exports.clone(),
                        kernel: s.kernel,
                        addrs: deployment.addrs_of(&s.id),
                        package: None,
                    })
                    .collect()
            }
        };
        self.kernel()?.entries = Some(entries);
        Ok(())
    }

    /// The deployment's services, listed once and then kept until a call
    /// finds them out of date.
    async fn entries(&mut self) -> Result<Vec<ServiceEntry>, WitError> {
        if self.kernel()?.entries.is_none() {
            self.refresh().await?;
        }
        Ok(self.kernel()?.entries.clone().unwrap_or_default())
    }

    /// The service `id`. A service the list does not have may have been
    /// added since: the list is read again once.
    async fn entry(&mut self, id: &str) -> Result<ServiceEntry, WitError> {
        if id == self.service {
            return Err(WitError::Invalid(format!(
                "{id} is this worker's own service: call its other workers with `peer`"
            )));
        }
        let find = |entries: Vec<ServiceEntry>| entries.into_iter().find(|e| e.id == id);
        if let Some(entry) = find(self.entries().await?) {
            return Ok(entry);
        }
        self.refresh().await?;
        find(self.entries().await?)
            .ok_or_else(|| WitError::NotFound(format!("the deployment runs no service {id}")))
    }

    /// The description of the service `entry`: from its package if the
    /// directory has it, else from one of its workers. Kept by digest.
    async fn description(&mut self, entry: &ServiceEntry) -> Result<Arc<Description>, WitError> {
        if let Some(d) = self.kernel()?.descriptions.get(&entry.digest) {
            return Ok(d.clone());
        }
        let description = match &entry.package {
            Some(package) => {
                let wasm = tokio::fs::read(package.component()).await.map_err(|e| {
                    WitError::Unavailable(format!("reading the package of {}: {e}", entry.id))
                })?;
                Description::of_component(&wasm, &package.manifest, &package.digest)
                    .map_err(|e| WitError::Invalid(format!("the package of {}: {e}", entry.id)))?
            }
            None => {
                let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
                let mesh = self.mesh.clone();
                let (pedigree, _root, _) = self.begin(DESCRIBE, &[]);
                let (answer, _, _) = send(
                    &mesh,
                    &entry.addrs,
                    DESCRIBE,
                    Vec::new(),
                    &mut None,
                    None,
                    true,
                    deadline,
                    &pedigree,
                )
                .await;
                let (value, _) = answer.map_err(WitError::from)?;
                Description::from_value(&value).map_err(|e| {
                    WitError::Invalid(format!("{} described itself wrongly: {e}", entry.id))
                })?
            }
        };
        if description.service != entry.id {
            return Err(WitError::Invalid(format!(
                "the workers listed for {} run {}",
                entry.id, description.service
            )));
        }
        let description = Arc::new(description);
        let state = self.kernel()?;
        state
            .descriptions
            .insert(description.digest.clone(), description.clone());
        if !entry.digest.is_empty() {
            state
                .descriptions
                .insert(entry.digest.clone(), description.clone());
        }
        Ok(description)
    }

    /// Calls `function` of `service` with `args` and its callables
    /// `handles`. Returns the result, the description that types it, and
    /// the link that answered.
    async fn call_service(
        &mut self,
        service: &str,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
    ) -> Result<Called, WitError> {
        let entry = self.entry(service).await?;
        let description = self.description(&entry).await?;
        let Some((_, info)) = description.function(function) else {
            return Err(WitError::NotFound(format!(
                "{service} exports no function {function}"
            )));
        };
        // A `once` function that names an effect key may repeat: its
        // callee takes each key once.
        let may_repeat = info.law.unwrap_or(Law::Once).may_repeat() || info.effect_key.is_some();
        let result = info.result.clone();
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let mesh = self.mesh.clone();
        let mut handles = Some(handles);
        let presenting = self.on_behalf(Some(service))?;
        let (pedigree, _root, _) = self.begin(function, &args);
        let (mut answer, mut link, sent) = send(
            &mesh,
            &entry.addrs,
            function,
            args.clone(),
            &mut handles,
            presenting.as_ref(),
            may_repeat,
            deadline,
            &pedigree,
        )
        .await;
        // No listed worker could be reached, and nothing was sent: the
        // list may be out of date. Read it again, once.
        if sent == 0 && answer.is_err() {
            self.refresh().await?;
            let entry = self.entry(service).await?;
            (answer, link, _) = send(
                &mesh,
                &entry.addrs,
                function,
                args,
                &mut handles,
                presenting.as_ref(),
                may_repeat,
                deadline,
                &pedigree,
            )
            .await;
        }
        let (value, handles) = answer.map_err(WitError::from)?;
        let link = link.ok_or_else(|| WitError::Unavailable("no link answered".into()))?;
        Ok(Called {
            value,
            handles,
            description,
            result,
            link,
        })
    }

    /// A call's result for the guest: its callables as handles, and its
    /// sessions as `dynamic.session` handles on the link that answered.
    /// Also returns the value as the guest sees it.
    fn returned(&mut self, called: Called) -> Result<(dynamic::Returned, Value), WitError> {
        let Called {
            mut value,
            handles,
            description,
            result,
            link,
        } = called;
        let mut found = Vec::new();
        if let Some(ty) = &result {
            sessions_in(&mut value, ty, &description, &mut found);
        }
        let mut sessions = Vec::with_capacity(found.len());
        for (number, resource) in found {
            let (interface, name) = split_resource(&resource);
            let session = SessionRef {
                link: link.clone(),
                number,
                service: description.service.clone(),
                digest: description.digest.clone(),
                interface: interface.to_string(),
                resource: name.to_string(),
            };
            sessions.push(
                self.table
                    .push(session)
                    .map_err(|e| WitError::Unavailable(e.to_string()))?,
            );
        }
        let payload = self
            .give(&value, handles)
            .map_err(|e| WitError::Invalid(e.to_string()))?;
        Ok((
            dynamic::Returned {
                value: payload,
                sessions,
            },
            value,
        ))
    }

    /// The guest's arguments: a list, one value per parameter.
    fn take_arguments(
        &mut self,
        args: WitPayload,
    ) -> wasmtime::Result<Result<Arguments, WitError>> {
        Ok(match self.take(args)? {
            Ok((value, handles)) => arguments(value).map(|args| (args, handles)),
            Err(e) => Err(e),
        })
    }

    /// Calls the deployment's service manager, by the contract's law.
    async fn manage(&mut self, function: &str, args: Vec<Value>) -> Result<Value, WitError> {
        let law = contract::law(function).unwrap_or(Law::Once);
        let addrs = match self.kernel()?.source.clone() {
            Source::Manager(addrs) => addrs,
            Source::Directory(directory) => {
                let managers = |entries: &[ServiceEntry]| -> Vec<String> {
                    entries
                        .iter()
                        .filter(|e| {
                            e.exports.iter().any(|i| {
                                noxerve_pkg::component::platform_interface(i) == Some("manage")
                            })
                        })
                        .flat_map(|e| e.addrs.clone())
                        .collect()
                };
                let cached = self.kernel()?.entries.clone();
                let mut addrs = cached.as_deref().map(managers).unwrap_or_default();
                if addrs.is_empty() {
                    // The manager may have been listed since.
                    let entries = directory.services().await.map_err(WitError::from)?;
                    addrs = managers(&entries);
                    self.kernel()?.entries = Some(entries);
                }
                addrs
            }
        };
        if addrs.is_empty() {
            return Err(WitError::Unavailable(format!(
                "the deployment runs no service manager: no service exports {}",
                contract::INTERFACE
            )));
        }
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let mesh = self.mesh.clone();
        let presenting = self.on_behalf(None)?;
        let (pedigree, _root, _) = self.begin(function, &args);
        let (answer, _, _) = send(
            &mesh,
            &addrs,
            function,
            args,
            &mut None,
            presenting.as_ref(),
            law.may_repeat(),
            deadline,
            &pedigree,
        )
        .await;
        answer.map(|(v, _)| v).map_err(WitError::from)
    }

    /// `manage.status`, read into the contract's types.
    async fn read_status(&mut self) -> Result<contract::Deployment, WitError> {
        let value = self.manage(contract::STATUS, Vec::new()).await?;
        contract::Deployment::from_value(&value).map_err(|e| off_contract(contract::STATUS, e))
    }

    async fn generation_of(&mut self, function: &str, args: Vec<Value>) -> Result<u64, WitError> {
        let value = self.manage(function, args).await?;
        contract::generation_from(&value).map_err(|e| off_contract(function, e))
    }
}

fn off_contract(function: &str, e: String) -> WitError {
    WitError::Invalid(format!(
        "the service manager answered {function} with a value outside the contract: {e}"
    ))
}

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

fn bounds(b: &manage::Bounds) -> contract::Bounds {
    contract::Bounds {
        min: b.min,
        max: b.max,
    }
}

fn wit_bounds(b: contract::Bounds) -> manage::Bounds {
    manage::Bounds {
        min: b.min,
        max: b.max,
    }
}

fn wit_state(s: contract::WorkerState) -> manage::WorkerState {
    match s {
        contract::WorkerState::Starting => manage::WorkerState::Starting,
        contract::WorkerState::Waiting => manage::WorkerState::Waiting,
        contract::WorkerState::Running => manage::WorkerState::Running,
        contract::WorkerState::Restarting => manage::WorkerState::Restarting,
        contract::WorkerState::Stopping => manage::WorkerState::Stopping,
    }
}

fn wit_deployment(d: contract::Deployment) -> manage::Deployment {
    manage::Deployment {
        generation: d.generation,
        services: d
            .services
            .into_iter()
            .map(|s| manage::ServiceStatus {
                id: s.id,
                version: s.version,
                digest: s.digest,
                exports: s.exports,
                kernel: s.kernel,
                bounds: wit_bounds(s.bounds),
                running: s.running,
            })
            .collect(),
        workers: d
            .workers
            .into_iter()
            .map(|w| manage::WorkerStatus {
                service: w.service,
                digest: w.digest,
                node: w.node,
                worker: w.worker,
                state: wit_state(w.state),
                addrs: w.addrs,
                restarts: w.restarts,
            })
            .collect(),
        unreachable: d.unreachable,
    }
}

impl manage::Host for WorkerState {
    async fn status(&mut self) -> wasmtime::Result<Result<manage::Deployment, WitError>> {
        Ok(self.read_status().await.map(wit_deployment))
    }

    async fn start(
        &mut self,
        service_id: String,
        b: manage::Bounds,
    ) -> wasmtime::Result<Result<u64, WitError>> {
        let args = vec![Value::Text(service_id), bounds(&b).to_value()];
        Ok(self.generation_of(contract::START, args).await)
    }

    async fn stop(&mut self, service_id: String) -> wasmtime::Result<Result<u64, WitError>> {
        Ok(self
            .generation_of(contract::STOP, vec![Value::Text(service_id)])
            .await)
    }

    async fn apply(
        &mut self,
        services: Vec<manage::Wanted>,
    ) -> wasmtime::Result<Result<u64, WitError>> {
        let wanted = services
            .iter()
            .map(|w| {
                contract::Wanted {
                    digest: w.digest.clone(),
                    bounds: bounds(&w.bounds),
                }
                .to_value()
            })
            .collect();
        Ok(self
            .generation_of(contract::APPLY, vec![Value::List(wanted)])
            .await)
    }

    async fn rollback(&mut self) -> wasmtime::Result<Result<u64, WitError>> {
        Ok(self.generation_of(contract::ROLLBACK, Vec::new()).await)
    }

    async fn logs(
        &mut self,
        service_id: String,
        cursor: String,
    ) -> wasmtime::Result<Result<manage::Output, WitError>> {
        let args = vec![Value::Text(service_id), Value::Text(cursor)];
        let value = match self.manage(contract::LOGS, args).await {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        Ok(contract::Output::from_value(&value)
            .map(|o| manage::Output {
                parts: o
                    .parts
                    .into_iter()
                    .map(|p| manage::LogPart {
                        service: p.service,
                        node: p.node,
                        worker: p.worker,
                        text: p.text,
                    })
                    .collect(),
                cursor: o.cursor,
            })
            .map_err(|e| off_contract(contract::LOGS, e)))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use noxerve_pkg::Manifest;
    use wasmtime::component::Resource;

    use super::super::tests::{HELLO_MANIFEST, HELLO_WASM, spawn_with};
    use super::super::{Host, HostError, Hosted, check_mode, types};
    use super::*;
    use crate::kernel::{Kernel, ServiceEntry, Services};
    use crate::worker::{Decision, Functions, Reply, Wasm, Worker};

    const HELLO: &str = "org.noxerve.example.hello";
    const GREET: &str = "example:hello/greet@0.1.0";
    const CONSOLE: &str = "org.example.console";

    /// The hello manifest, as service `id`, in kernel mode.
    fn kernel_manifest(id: &str) -> Manifest {
        let text = HELLO_MANIFEST
            .replacen("[service]\n", "[service]\nmode = \"kernel\"\n", 1)
            .replace(HELLO, id);
        Manifest::parse(&text).unwrap()
    }

    /// Waits, a bounded number of rounds, until `done`.
    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("gave up waiting until {what}");
    }

    /// Two workers of the hello service, joined.
    async fn hellos(host: &Arc<Host>, root: &Path) -> Vec<Worker> {
        let mut workers: Vec<Worker> = Vec::new();
        for i in 0..2 {
            let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
            let wasm = Wasm::new(
                host.clone(),
                HELLO_WASM,
                manifest,
                "test",
                root.join(i.to_string()),
            )
            .unwrap();
            let mut b = Worker::builder("").wasm(wasm).admit(|_| Decision::Allow);
            if let Some(first) = workers.first() {
                b = b.join(first.addrs()[0].clone());
            }
            workers.push(b.start().await.unwrap());
        }
        until("both hello workers see both", || {
            workers.iter().all(|w| w.peers().len() == 2)
        })
        .await;
        workers
    }

    fn entry(id: &str, workers: &[Worker], exports: &[&str]) -> ServiceEntry {
        ServiceEntry {
            id: id.into(),
            version: "0.1.0".into(),
            digest: "test".into(),
            exports: exports.iter().map(|e| e.to_string()).collect(),
            kernel: false,
            addrs: workers.iter().map(|w| w.addrs()[0].clone()).collect(),
            package: None,
        }
    }

    /// A component in kernel mode, as service `CONSOLE`.
    async fn console(root: &Path, grant: Kernel) -> Hosted {
        spawn_with(root, kernel_manifest(CONSOLE), Some(grant))
            .await
            .unwrap()
    }

    fn payload(s: &mut WorkerState, args: Vec<Value>) -> WitPayload {
        s.give(&Value::List(args), Vec::new()).unwrap()
    }

    fn text(s: &str) -> Value {
        Value::Text(s.into())
    }

    /// The value a call returned, with its callables.
    fn unpack(s: &mut WorkerState, returned: &mut dynamic::Returned) -> (Value, Vec<Handle>) {
        let p = WitPayload {
            data: returned.value.data.clone(),
            callables: std::mem::take(&mut returned.value.callables),
        };
        s.take(p).unwrap().unwrap()
    }

    fn borrow(r: &Resource<SessionRef>) -> Resource<SessionRef> {
        Resource::new_borrow(r.rep())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn describes_and_calls_another_service() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::new(None).unwrap());
        let hello = hellos(&host, &dir.path().join("hello")).await;
        let ids: Vec<_> = hello.iter().map(Worker::id).collect();
        let directory = Services::new(vec![entry(HELLO, &hello, &[GREET])]);
        let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
        let s = console.store.data_mut();

        // The deployment's services, as the directory lists them.
        let services = dynamic::Host::services(s).await.unwrap().unwrap();
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].id, HELLO);
        assert_eq!(services[0].exports, vec![GREET.to_string()]);

        // The description, from a worker: functions, types and laws.
        let described = dynamic::Host::describe(s, HELLO.into())
            .await
            .unwrap()
            .unwrap();
        let (value, _) = s.take(described).unwrap().unwrap();
        let d = Description::from_value(&value).unwrap();
        assert_eq!(d.service, HELLO);
        assert_eq!(d.interfaces[0].name, GREET);
        let (_, echo) = d.function("greet.echo").unwrap();
        assert_eq!(echo.law, Some(Law::ReadOnly));
        let (_, open) = d.function("greet.[constructor]session").unwrap();
        assert_eq!(open.law, Some(Law::Once));
        assert!(d.types.contains_key(&format!("{GREET}#whoami-info")));

        // Calls by name, short or full.
        for name in ["greet.echo", &format!("{GREET}.echo")] {
            let args = payload(s, vec![text("hi")]);
            let mut r = dynamic::Host::call(s, HELLO.into(), name.into(), args)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(unpack(s, &mut r).0, text("hi"));
            assert!(r.sessions.is_empty());
        }
        let args = payload(s, vec![]);
        let mut r = dynamic::Host::call(s, HELLO.into(), "greet.whoami".into(), args)
            .await
            .unwrap()
            .unwrap();
        let Value::Map(who) = unpack(s, &mut r).0 else {
            panic!("whoami is a record")
        };
        assert!(matches!(who["worker"], Value::Int(w) if ids.contains(&(w as u64))));

        // A callable in the result is borrowed from the worker that gave it.
        let args = payload(s, vec![]);
        let mut r = dynamic::Host::call(s, HELLO.into(), "greet.greeter".into(), args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.value.callables.len(), 1);
        let greeter = r.value.callables.remove(0);
        let args = s.give(&Value::Null, Vec::new()).unwrap();
        let greeting = types::HostCallable::call(s, greeter, args)
            .await
            .unwrap()
            .unwrap();
        let (greeting, _) = s.take(greeting).unwrap().unwrap();
        assert!(
            matches!(&greeting, Value::Text(t) if t.starts_with("hello")),
            "{greeting:?}"
        );

        // What is not there.
        let args = payload(s, vec![]);
        let r = dynamic::Host::call(s, HELLO.into(), "greet.nope".into(), args).await;
        assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));
        let args = payload(s, vec![]);
        let r = dynamic::Host::call(s, "org.example.none".into(), "a.b".into(), args).await;
        assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));
        let args = payload(s, vec![]);
        let r = dynamic::Host::call(s, CONSOLE.into(), "greet.echo".into(), args).await;
        assert!(matches!(r.unwrap(), Err(WitError::Invalid(_))));
        let args = payload(s, vec![text("hi"), text("again")]);
        let r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args).await;
        assert!(r.unwrap().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sessions_stay_on_their_worker() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::new(None).unwrap());
        let hello = hellos(&host, &dir.path().join("hello")).await;
        let directory = Services::new(vec![entry(HELLO, &hello, &[GREET])]);
        let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
        let s = console.store.data_mut();

        let args = payload(s, vec![text("ada")]);
        let session = dynamic::HostSession::open(s, HELLO.into(), "greet.session".into(), args)
            .await
            .unwrap()
            .unwrap();
        let (link, number) = {
            let r = s.table.get(&session).unwrap();
            (r.link.clone(), r.number)
        };
        for expected in [1, 2] {
            let args = payload(s, vec![]);
            let mut r = dynamic::HostSession::call(s, borrow(&session), "greet".into(), args)
                .await
                .unwrap()
                .unwrap();
            let (greeting, _) = unpack(s, &mut r);
            assert!(
                matches!(&greeting, Value::Text(t) if t.starts_with("hello, ada, from worker")),
                "{greeting:?}"
            );
            let args = payload(s, vec![]);
            let mut r = dynamic::HostSession::call(s, borrow(&session), "count".into(), args)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(unpack(s, &mut r).0, Value::Int(expected));
        }
        let args = payload(s, vec![]);
        let r = dynamic::HostSession::call(s, borrow(&session), "nope".into(), args).await;
        assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));

        // The service refuses a session without a name: its error.
        let args = payload(s, vec![text("")]);
        let refused = dynamic::HostSession::open(s, HELLO.into(), "greet.session".into(), args)
            .await
            .unwrap();
        assert!(
            matches!(&refused, Err(WitError::Remote(m)) if m == "a session needs a name"),
            "{refused:?}"
        );

        // Dropping the handle closes the session on its worker.
        let count = "greet.[method]session.count";
        let at = || vec![Value::Text(format!("{SESSION}{number}"))];
        let deadline = || link.driver.deadline(crate::mesh::CALL_DEADLINE);
        assert!(
            link.call_any(count, at(), vec![], None, deadline(), None)
                .await
                .is_ok()
        );
        dynamic::HostSession::drop(s, session).await.unwrap();
        let mut closed = false;
        for _ in 0..400 {
            if link
                .call_any(count, at(), vec![], None, deadline(), None)
                .await
                .is_err()
            {
                closed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(closed, "the session stayed open");
        let again = link
            .call_any(DROP_SESSION, at(), vec![], None, deadline(), None)
            .await;
        assert_eq!(again.unwrap_err().kind, FailureKind::NotFound);
    }

    /// Runs of the functions of a program's own service whose first run of each
    /// fails as if its worker were unreachable.
    #[derive(Default)]
    struct Runs {
        once: AtomicUsize,
        idempotent: AtomicUsize,
    }

    fn flaky(count: &AtomicUsize) -> Result<Reply, Failure> {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(Failure::new(
                FailureKind::Unavailable,
                "the first run fails",
            ))
        } else {
            Ok(Reply::new(Value::Text("done".into())))
        }
    }

    async fn flaky_worker(runs: &Arc<Runs>, join: Option<String>) -> Worker {
        let (a, b) = (runs.clone(), runs.clone());
        let functions = Functions::new()
            .add("flaky.charge", move |_| {
                let runs = a.clone();
                async move { flaky(&runs.once) }
            })
            .add_with("flaky.put", Law::Idempotent, move |_| {
                let runs = b.clone();
                async move { flaky(&runs.idempotent) }
            });
        let mut b = Worker::builder("org.example.flaky")
            .admit(|_| Decision::Allow)
            .functions(functions);
        if let Some(addr) = join {
            b = b.join(addr);
        }
        b.start().await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_callee_law_decides_resends() {
        let dir = tempfile::tempdir().unwrap();
        let runs = Arc::new(Runs::default());
        let a = flaky_worker(&runs, None).await;
        let b = flaky_worker(&runs, Some(a.addrs()[0].clone())).await;
        until("both flaky workers see both", || {
            a.peers().len() == 2 && b.peers().len() == 2
        })
        .await;
        // An address where nothing listens comes first: nothing is sent
        // there, so the call moves on whatever its law.
        let mut listed = entry("org.example.flaky", &[a, b], &[]);
        let nowhere = dir.path().join("nowhere.sock");
        listed
            .addrs
            .insert(0, format!("unix://{}", nowhere.display()));
        let directory = Services::new(vec![listed]);
        let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
        let s = console.store.data_mut();

        // A program's own functions are described by their names and laws.
        let described = dynamic::Host::describe(s, "org.example.flaky".into())
            .await
            .unwrap()
            .unwrap();
        let (value, _) = s.take(described).unwrap().unwrap();
        let d = Description::from_value(&value).unwrap();
        assert_eq!(
            d.function("flaky.put").unwrap().1.law,
            Some(Law::Idempotent)
        );
        assert_eq!(d.function("flaky.charge").unwrap().1.law, Some(Law::Once));

        // `once`: it ran, failed, and is not sent again.
        let args = payload(s, vec![]);
        let r = dynamic::Host::call(s, "org.example.flaky".into(), "flaky.charge".into(), args)
            .await
            .unwrap();
        assert!(matches!(r, Err(WitError::Unavailable(_))), "{r:?}");
        assert_eq!(runs.once.load(Ordering::SeqCst), 1);

        // `idempotent`: it runs again, on another worker, and succeeds.
        let args = payload(s, vec![]);
        let mut r = dynamic::Host::call(s, "org.example.flaky".into(), "flaky.put".into(), args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unpack(s, &mut r).0, text("done"));
        assert_eq!(runs.idempotent.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_kernel_call_acts_as_its_caller_with_a_narrowed_credential() {
        use crate::credentials::{Credentials, checked};
        use noxerve_credential::{Claims, IssuerKey, TrustSet};
        use noxerve_pkg::Who;

        const NOTES: &str = "org.example.notes";
        let issuer = IssuerKey::from_seed(&[8; 32]);
        let credentials = Credentials::new(
            TrustSet::new([issuer.public_key()]).at_epoch(2),
            Default::default(),
        );
        // The callee: who called, and the credential it was shown.
        let shown: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let functions = {
            let shown = shown.clone();
            Functions::new()
                .add_with("notes.who", Law::ReadOnly, move |req| {
                    let shown = shown.clone();
                    async move {
                        let caller = req.caller().expect("only callers with credentials");
                        shown.lock().unwrap().push(caller.credential().to_vec());
                        Ok(Reply::new(Value::Text(caller.subject.clone())))
                    }
                })
                .access("*", [Who::Authenticated])
        };
        let notes = Worker::builder(NOTES)
            .credentials(credentials.clone())
            .admit(|_| Decision::Allow)
            .functions(functions)
            .start()
            .await
            .unwrap();
        let directory = Services::new(vec![entry(NOTES, std::slice::from_ref(&notes), &[])]);
        let dir = tempfile::tempdir().unwrap();
        let mut console = console(dir.path(), Kernel::new(directory)).await;
        let me = console.store.data().mesh.peer_id();
        let s = console.store.data_mut();
        let call = async |s: &mut WorkerState| {
            let args = payload(s, vec![]);
            dynamic::Host::call(s, NOTES.into(), "notes.who".into(), args)
                .await
                .unwrap()
        };

        // Running a call for no caller, the console presents nothing: it
        // never acts as itself.
        let r = call(s).await;
        assert!(matches!(r, Err(WitError::Denied(_))), "{r:?}");

        // Running a call for ada, it acts as ada, twice with one copy.
        let ada = Credential::issue(&issuer, &Claims::new("ada", 2))
            .unwrap()
            .to_bytes();
        s.caller = Some(checked(
            &credentials,
            ada.clone(),
            CONSOLE,
            "greet.echo",
            noxerve_net::PeerId([4; 32]),
        ));
        for _ in 0..2 {
            let mut r = call(s).await.unwrap();
            assert_eq!(unpack(s, &mut r).0, text("ada"));
        }
        let shown = shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0], shown[1]);
        // The copy is narrowed: to calls of this service, from this worker.
        let copy = Credential::from_bytes(&shown[0]).unwrap();
        assert_eq!(copy.blocks(), 2);
        let other = noxerve_credential::Request::call(
            NOTES,
            "notes.who",
            noxerve_credential::CallHint::ReadOnly,
        );
        assert!(
            credentials
                .check(&shown[0], &other.clone().with_peer(me.0))
                .is_err(),
            "no policy"
        );
        let checker = noxerve_credential::Checker::new(credentials.trust(), Default::default());
        let authenticate = |request: &noxerve_credential::Request| {
            checker.authenticate(&shown[0], request).map(|_| ())
        };
        assert!(authenticate(&other.clone().with_peer(me.0)).is_ok());
        assert_eq!(
            authenticate(&other.clone().with_peer([4; 32]))
                .unwrap_err()
                .name(),
            "peer"
        );
        let elsewhere = noxerve_credential::Request::call(
            HELLO,
            "greet.echo",
            noxerve_credential::CallHint::ReadOnly,
        );
        assert!(authenticate(&elsewhere.with_peer(me.0)).is_err());
        assert!(authenticate(&noxerve_credential::Request::manage(NOTES).with_peer(me.0)).is_err());

        // Revoking ada's credential revokes the copy.
        let mut trust = credentials.trust();
        trust
            .revoked
            .insert(Credential::from_bytes(&ada).unwrap().id());
        credentials.set_trust(trust).unwrap();
        let r = call(s).await;
        assert!(
            matches!(&r, Err(WitError::Denied(m)) if m.contains("revoked")),
            "{r:?}"
        );
        notes.shutdown().await;
    }

    #[test]
    fn a_copy_allows_its_callee_its_worker_and_nothing_else() {
        use noxerve_credential::{
            CallHint, Checker, Claims, IssuerKey, Policy, Principal, Request, Rule, TrustSet,
        };

        const NOTES: &str = "org.example.notes";
        let me = [1; 32];
        let issuer = IssuerKey::from_seed(&[8; 32]);
        let policy = Policy::new(
            [Action::Call, Action::Manage]
                .map(|action| Rule {
                    principal: Principal::Subject("root".into()),
                    action,
                    target: Target::parse(NOTES).unwrap(),
                })
                .into(),
        );
        let checker = Checker::new(TrustSet::new([issuer.public_key()]).at_epoch(2), policy);
        let check = |credential: &[u8], request: Request, peer: [u8; 32]| {
            checker
                .check(credential, &request.with_peer(peer))
                .map(|_| ())
                .map_err(|refusal| refusal.name())
        };
        let read = || Request::call(NOTES, "notes.who", CallHint::ReadOnly);
        let manage = || Request::manage(NOTES);
        let root = Credential::issue(&issuer, &Claims::new("root", 2)).unwrap();

        // For a service: its functions, and no management.
        let copy = narrowed(&root.to_bytes(), Some(NOTES), me).unwrap();
        assert_eq!(check(&copy, read(), me), Ok(()));
        assert_eq!(check(&copy, manage(), me), Err("action"));
        assert_eq!(check(&copy, read(), [2; 32]), Err("peer"));

        // For the service manager: both, from this worker only.
        let copy = narrowed(&root.to_bytes(), None, me).unwrap();
        assert_eq!(check(&copy, read(), me), Ok(()));
        assert_eq!(check(&copy, manage(), me), Ok(()));
        assert_eq!(check(&copy, manage(), [2; 32]), Err("peer"));

        // What the holder restricted to calls manages nothing.
        let calls = root
            .attenuate(&Restrictions::none().actions([Action::Call]))
            .unwrap();
        let copy = narrowed(&calls.to_bytes(), None, me).unwrap();
        assert_eq!(check(&copy, read(), me), Ok(()));
        assert_eq!(check(&copy, manage(), me), Err("action"));

        // A credential with no room for one more block is never presented
        // as it is: its receiver could act as the caller.
        let mut full = root;
        while full.blocks() < MAX_BLOCKS {
            assert!(narrowed(&full.to_bytes(), None, me).is_ok());
            full = full
                .attenuate(&Restrictions::none().actions([Action::Call]))
                .unwrap();
        }
        assert_eq!(check(&full.to_bytes(), read(), [2; 32]), Ok(()));
        for service in [Some(NOTES), None] {
            let refused = narrowed(&full.to_bytes(), service, me);
            assert!(matches!(refused, Err(WitError::Denied(_))), "{refused:?}");
        }
    }

    /// The calls a service manager got: function and arguments.
    type Calls = Arc<Mutex<Vec<(String, Vec<Value>)>>>;

    /// The test double of a service manager: answers the `manage` contract
    /// from a fixed deployment, and records the calls it gets.
    async fn manager(deployment: contract::Deployment, calls: Calls) -> Worker {
        let mut functions = Functions::new();
        for (name, law) in contract::FUNCTIONS {
            let (deployment, calls) = (deployment.clone(), calls.clone());
            functions = functions.add_with(name, law, move |req| {
                let (deployment, calls) = (deployment.clone(), calls.clone());
                async move {
                    calls
                        .lock()
                        .unwrap()
                        .push((name.to_string(), req.args.clone()));
                    let value = match name {
                        contract::STATUS => deployment.to_value(),
                        contract::LOGS => contract::Output {
                            parts: vec![contract::LogPart {
                                service: HELLO.into(),
                                node: "node-a".into(),
                                worker: None,
                                text: "started\n".into(),
                            }],
                            cursor: "1".into(),
                        }
                        .to_value(),
                        _ => contract::generation(deployment.generation + 1),
                    };
                    Ok(Reply::new(value))
                }
            });
        }
        Worker::builder("org.example.manager")
            .admit_any()
            .functions(functions)
            .start()
            .await
            .unwrap()
    }

    fn deployment(hello: &[Worker]) -> contract::Deployment {
        contract::Deployment {
            generation: 4,
            services: vec![contract::ServiceStatus {
                id: HELLO.into(),
                version: "0.1.0".into(),
                digest: "test".into(),
                exports: vec![GREET.into()],
                kernel: false,
                bounds: contract::Bounds {
                    min: Some(1),
                    max: None,
                },
                running: hello.len() as u32,
            }],
            workers: hello
                .iter()
                .map(|w| contract::WorkerStatus {
                    service: HELLO.into(),
                    digest: "test".into(),
                    node: "node-a".into(),
                    worker: Some(w.id()),
                    state: contract::WorkerState::Running,
                    addrs: w.addrs(),
                    restarts: 0,
                })
                .collect(),
            unreachable: vec![],
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn manage_calls_the_service_manager() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::new(None).unwrap());
        let hello = hellos(&host, &dir.path().join("hello")).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let m = manager(deployment(&hello), calls.clone()).await;
        let mut console = console(&dir.path().join("console"), Kernel::managed_by(m.addrs())).await;
        let s = console.store.data_mut();

        let status = manage::Host::status(s).await.unwrap().unwrap();
        assert_eq!(status.generation, 4);
        assert_eq!(status.services[0].id, HELLO);
        assert_eq!(status.services[0].bounds.min, Some(1));
        assert_eq!(status.workers.len(), 2);
        assert!(matches!(
            status.workers[0].state,
            manage::WorkerState::Running
        ));

        let bounds = manage::Bounds {
            min: Some(2),
            max: None,
        };
        assert_eq!(
            manage::Host::start(s, HELLO.into(), bounds)
                .await
                .unwrap()
                .unwrap(),
            5
        );
        assert_eq!(
            manage::Host::stop(s, HELLO.into()).await.unwrap().unwrap(),
            5
        );
        let wanted = vec![manage::Wanted {
            digest: "ab".into(),
            bounds: manage::Bounds {
                min: None,
                max: Some(3),
            },
        }];
        assert_eq!(manage::Host::apply(s, wanted).await.unwrap().unwrap(), 5);
        assert_eq!(manage::Host::rollback(s).await.unwrap().unwrap(), 5);
        let logs = manage::Host::logs(s, HELLO.into(), String::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(logs.cursor, "1");
        assert_eq!(logs.parts[0].text, "started\n");

        // The manager got the contract's values.
        let got = calls.lock().unwrap().clone();
        let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                contract::STATUS,
                contract::START,
                contract::STOP,
                contract::APPLY,
                contract::ROLLBACK,
                contract::LOGS
            ]
        );
        assert_eq!(
            got[1].1,
            vec![
                text(HELLO),
                contract::Bounds {
                    min: Some(2),
                    max: None
                }
                .to_value()
            ]
        );
        assert_eq!(
            contract::wanted_from(&got[3].1[0]).unwrap()[0].bounds.max,
            Some(3)
        );

        // The services and their workers come from the manager too.
        let services = dynamic::Host::services(s).await.unwrap().unwrap();
        assert_eq!(services[0].id, HELLO);
        let args = payload(s, vec![text("hi")]);
        let mut r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unpack(s, &mut r).0, text("hi"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_directory_names_the_service_manager() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let m = manager(deployment(&[]), calls).await;
        let directory = Services::new(vec![]);
        let mut console =
            console(&dir.path().join("console"), Kernel::new(directory.clone())).await;
        let s = console.store.data_mut();

        // No service exports the contract: there is no manager to call.
        let r = manage::Host::status(s).await.unwrap();
        assert!(matches!(r, Err(WitError::Unavailable(_))), "{r:?}");

        // Once the host program lists one, it answers.
        directory.set(vec![entry(
            "org.example.manager",
            std::slice::from_ref(&m),
            &[contract::INTERFACE],
        )]);
        let status = manage::Host::status(s).await.unwrap().unwrap();
        assert_eq!(status.generation, 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_package_describes_its_service() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("manifest.toml"), HELLO_MANIFEST).unwrap();
        std::fs::write(src.join("service.wasm"), HELLO_WASM).unwrap();
        let package = noxerve_pkg::pack(&src, &dir.path().join("out")).unwrap();
        let store = crate::packages::PackageStore::new(
            dir.path(),
            crate::packages::InstallPolicy::AllowUnsigned,
        );
        let (installed, _) = store.install(&package).unwrap();
        // No worker runs it: the description comes from the package alone.
        let directory = Services::new(vec![ServiceEntry {
            id: HELLO.into(),
            digest: installed.digest.clone(),
            package: Some(installed.clone()),
            ..Default::default()
        }]);
        let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
        let s = console.store.data_mut();
        let described = dynamic::Host::describe(s, HELLO.into())
            .await
            .unwrap()
            .unwrap();
        let (value, _) = s.take(described).unwrap().unwrap();
        let d = Description::from_value(&value).unwrap();
        assert_eq!(d.digest, installed.digest);
        assert_eq!(d.mode, Some(noxerve_pkg::Mode::User));
        assert!(d.function("greet.echo").is_some());
        // Calling it needs a worker.
        let args = payload(s, vec![text("hi")]);
        let r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args).await;
        assert!(matches!(r.unwrap(), Err(WitError::Unavailable(_))));
    }

    #[tokio::test]
    async fn kernel_mode_needs_the_manifest_and_the_grant() {
        let dir = tempfile::tempdir().unwrap();
        let grant = || Kernel::new(Services::default());
        // Declared but not granted.
        let r = spawn_with(dir.path(), kernel_manifest(CONSOLE), None).await;
        assert!(matches!(r, Err(HostError::KernelMode(_))));
        // Granted but not declared.
        let user = Manifest::parse(HELLO_MANIFEST).unwrap();
        let r = spawn_with(dir.path(), user.clone(), Some(grant())).await;
        assert!(matches!(r, Err(HostError::KernelMode(_))));
        // Neither: user mode, and the kernel interfaces refuse.
        let mut hosted = spawn_with(dir.path(), user, None).await.unwrap();
        let s = hosted.store.data_mut();
        let r = dynamic::Host::services(s).await.unwrap();
        assert!(matches!(r, Err(WitError::Denied(_))));
        let r = manage::Host::status(s).await.unwrap();
        assert!(matches!(r, Err(WitError::Denied(_))));
    }

    /// A component of the world `world` of `wit`, which can use the
    /// platform's interfaces.
    fn component(wit: &str, world: &str) -> Vec<u8> {
        let mut resolve = wit_parser::Resolve::default();
        resolve
            .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
            .unwrap();
        let pkg = resolve.push_str("test.wit", wit).unwrap();
        let world = resolve.select_world(&[pkg], Some(world)).unwrap();
        let mut module = wit_component::dummy_module(
            &resolve,
            world,
            wit_parser::ManglingAndAbi::Standard32,
            wit_component::IndexType::I32,
        );
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            false,
        )
        .unwrap();
        wit_component::ComponentEncoder::default()
            .module(&module)
            .unwrap()
            .validate(true)
            .encode()
            .unwrap()
    }

    const SHELL_WIT: &str = "package test:shell@0.1.0;
world shell {
    include noxerve:platform/kernel-worker@0.1.0;
}
";

    const SHELL_MANIFEST: &str = r#"[service]
id = "org.example.shell"
name = "Shell"
version = "0.1.0"
world = "test:shell/shell@0.1.0"

[interfaces]
exports = []
imports = []
"#;

    #[tokio::test]
    async fn only_the_kernel_linker_has_the_kernel_interfaces() {
        let host = Host::new(None).unwrap();
        let shell = host.compile(&component(SHELL_WIT, "shell")).unwrap();
        let user = host.user.instantiate_pre(&shell).map(|_| ()).unwrap_err();
        assert!(user.to_string().contains("dynamic"), "{user:#}");
        host.kernel.instantiate_pre(&shell).unwrap();

        // The check before linking names the reason.
        let manifest = Manifest::parse(SHELL_MANIFEST).unwrap();
        let r = check_mode(&host.engine, &shell, &manifest, false);
        assert!(
            matches!(&r, Err(HostError::KernelMode(m)) if m.contains("kernel interfaces, without kernel mode")),
            "{r:?}"
        );
        let declared = SHELL_MANIFEST.replace("[service]\n", "[service]\nmode = \"kernel\"\n");
        let manifest = Manifest::parse(&declared).unwrap();
        check_mode(&host.engine, &shell, &manifest, true).unwrap();
        assert!(check_mode(&host.engine, &shell, &manifest, false).is_err());
    }

    /// Writes a package of `files` as it is, without the checks of `pack`.
    fn write_package(path: &Path, files: &[(&str, Vec<u8>)]) {
        let encoder = zstd::Encoder::new(std::fs::File::create(path).unwrap(), 3).unwrap();
        let mut tar = tar::Builder::new(encoder);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_slice()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn the_package_store_refuses_undeclared_kernel_imports() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::packages::PackageStore::new(
            dir.path(),
            crate::packages::InstallPolicy::AllowUnsigned,
        );
        let shell = component(SHELL_WIT, "shell");
        let package = dir.path().join("shell.nox");
        write_package(
            &package,
            &[
                ("manifest.toml", SHELL_MANIFEST.as_bytes().to_vec()),
                ("service.wasm", shell.clone()),
            ],
        );
        let refused = store.install(&package).unwrap_err().to_string();
        assert!(
            refused.contains("a kernel interface, without kernel mode"),
            "{refused}"
        );

        let declared = SHELL_MANIFEST.replace("[service]\n", "[service]\nmode = \"kernel\"\n");
        write_package(
            &package,
            &[
                ("manifest.toml", declared.into_bytes()),
                ("service.wasm", shell),
            ],
        );
        let (installed, _) = store.install(&package).unwrap();
        assert_eq!(installed.manifest.service.mode, noxerve_pkg::Mode::Kernel);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_starts_in_kernel_mode_only_with_both() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::new(None).unwrap());
        let wasm = |manifest: Manifest, root: &str| {
            Wasm::new(
                host.clone(),
                HELLO_WASM,
                manifest,
                "test",
                dir.path().join(root),
            )
            .unwrap()
        };
        let grant = || Kernel::new(Services::default());
        let w = Worker::builder("")
            .admit_any()
            .wasm(wasm(kernel_manifest(CONSOLE), "a").kernel(grant()))
            .start()
            .await
            .unwrap();
        assert_eq!(w.service(), CONSOLE);
        assert!(
            Worker::builder("")
                .admit_any()
                .wasm(wasm(kernel_manifest(CONSOLE), "b"))
                .start()
                .await
                .is_err()
        );
        let user = Manifest::parse(HELLO_MANIFEST).unwrap();
        assert!(
            Worker::builder("")
                .admit_any()
                .wasm(wasm(user, "c").kernel(grant()))
                .start()
                .await
                .is_err()
        );
    }
}
