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
//! link did not open), when the worker refused it, or when the callee's
//! law for the function, from the service's description or from the
//! `manage` contract, allows it; at most [`SENDS`] times in all, besides
//! those refused. A refusal says that nothing of the call ran, so it
//! counts as no send, whatever the law, and each listed worker is tried
//! once at most.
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

use super::bindings::platform::dynamic;
use super::guest::arguments;
use super::{SESSION, WitError, WitPayload, WorkerState};
use crate::callables::Handle;
use crate::credentials::Presenting;
use crate::driver::Deadline;
use crate::kernel::{Kernel, ServiceEntry, Source};
use crate::machines::calls::{Tried, said};
use crate::mesh::{Answer, Link, Mesh};
use crate::pedigree::Pedigree;
use crate::wire::{DESCRIBE, DROP_SESSION, Failure, FailureKind};
use noxerve_placement::draw::{self, Purpose};
use noxerve_placement::tries::{Attempts, PICKS, Said};
use wasmtime::component::Resource;

mod manager;
mod services;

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

/// The failure of a call to a service that lists no worker. It is a
/// refusal, since nothing went out.
pub(super) fn unlisted() -> Failure {
    Failure::refused("no worker of the service is listed")
}

fn denied() -> WitError {
    WitError::Denied("this worker's host did not grant it kernel mode".into())
}

/// Sends `function` to one of the workers of `service` at `addrs` and
/// waits for the answer, by `deadline`. With no `service`, as for the
/// service manager a host program names by its addresses alone, the links
/// open as toward this worker's own service. A worker whose link does not
/// open is skipped, since nothing was sent to it, and so is one that
/// refused the call, since nothing of it ran there. A call that may have
/// run is sent again, to the next worker, only if the callee's function
/// may repeat (its law allows it, or it names an effect key) and it failed
/// with `unavailable` or `timeout`. It chooses [`PICKS`] workers at most,
/// refused or not ([`Attempts::goes_on`]). A refusal is the answer only if
/// no attempt before it may have run ([`Tried`]). Returns the answer, the
/// link that gave it, and how many times the call was sent. The callables
/// in `handles` go with the call to the last worker it may choose, and the
/// others get copies, refcounted references to the same callables. They
/// stay there if the call never reached that worker.
#[allow(clippy::too_many_arguments)]
async fn send(
    mesh: &Arc<Mesh>,
    service: Option<&str>,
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
    // Each worker by its address.
    let (mut attempts, mut tried) = (Attempts::default(), Tried::default());
    let mut last = Err(unlisted());
    let picks = order.len().min(PICKS);
    for (i, addr) in order.iter().take(picks).enumerate() {
        if mesh.driver.passed(deadline) {
            return (
                Err(failure(FailureKind::Timeout, "the deadline passed")),
                None,
                sent,
            );
        }
        let at = addr.as_str();
        attempts.send(at);
        let dialed = match service {
            Some(service) => mesh.dial_service(addr, service).await,
            None => mesh.dial(addr).await,
        };
        let link = match dialed {
            Ok(link) => link,
            Err(f) => {
                attempts.ended(Said::Unsent);
                last = Err(f);
                continue;
            }
        };
        let left = i + 1 < picks;
        // Callables go with the last worker; the others are passed copies,
        // each holding its own reference to the same callables.
        let these = if left {
            handles
                .as_ref()
                .map(|h| h.iter().map(Handle::duplicate).collect())
        } else {
            handles.take()
        }
        .unwrap_or_default();
        tried.sent(at);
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
        let said = said(true, answer.as_ref().err());
        attempts.ended(said);
        tried.attempted(at, true, answer.as_ref().err());
        // A `timeout` near the deadline is the deadline's, and ends the
        // call. An earlier one is the callee's own.
        let goes_on = match &answer {
            Err(f) => f.is_retryable() && (f.kind != FailureKind::Timeout || mesh.early(deadline)),
            Ok(_) => false,
        };
        if !(left && goes_on && attempts.goes_on(said, may_repeat, SENDS)) {
            return (tried.answer(answer), Some(link), sent);
        }
        last = answer;
    }
    (tried.answer(last), None, sent)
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
        let Some(caller) = self.context().caller else {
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
                    Some(&entry.id),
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
        self.may_call(function, info.law).map_err(WitError::from)?;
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
            Some(&entry.id),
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
                Some(&entry.id),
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
        let sessions: Vec<SessionRef> = found
            .into_iter()
            .map(|(number, resource)| {
                let (interface, name) = split_resource(&resource);
                SessionRef {
                    link: link.clone(),
                    number,
                    service: description.service.clone(),
                    digest: description.digest.clone(),
                    interface: interface.to_string(),
                    resource: name.to_string(),
                }
            })
            .collect();
        let (sessions, payload) = self.give_returned(sessions, &value, handles)?;
        Ok((
            dynamic::Returned {
                value: payload,
                sessions,
            },
            value,
        ))
    }

    /// Gives the guest a result's sessions, and its value with its
    /// callables, all of them or none. If the resource table cannot take
    /// them all, or the value cannot be given, every session already pushed
    /// is taken out again, which closes it on its worker.
    pub(super) fn give_returned<S: Send + 'static>(
        &mut self,
        sessions: Vec<S>,
        value: &Value,
        handles: Vec<Handle>,
    ) -> Result<(Vec<Resource<S>>, WitPayload), WitError> {
        let sessions = super::isolation::push_all(&mut self.table, sessions)
            .map_err(|e| WitError::Unavailable(e.to_string()))?;
        match self.give(value, handles) {
            Ok(payload) => Ok((sessions, payload)),
            Err(e) => {
                for session in sessions {
                    let _ = self.table.delete(session);
                }
                Err(WitError::Invalid(e.to_string()))
            }
        }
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
}

#[cfg(test)]
mod tests;
