//! Invoking callables, on this worker and on others (protocol.md, section
//! 9.4), and giving calls to this worker's own functions.

use super::*;
use crate::serve::Told;

/// The name that an invocation has among the calls of the call that makes
/// it. Its arguments are the callable's owner and local id, and the
/// argument: so a call that runs again, with the same callable, makes the
/// same invocation.
const INVOKE: &str = "callables.invoke";

/// A call given to this worker's functions, admitted and not started.
/// Dropped, it ends unstarted.
pub(crate) struct Unstarted {
    go: oneshot::Sender<()>,
    answer: oneshot::Receiver<Answer>,
    driver: Arc<Driver>,
    deadline: Deadline,
}

impl Unstarted {
    /// Starts the call, and waits for its answer.
    pub(crate) async fn run(self) -> Answer {
        let _ = self.go.send(());
        wait(&self.driver, self.answer, self.deadline).await
    }
}

impl Mesh {
    /// Gives a call to this worker's functions, and waits for its answer.
    pub(super) async fn send_job(
        &self,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        from: Origin,
        deadline: Deadline,
    ) -> Answer {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(Job::Call {
                function,
                args,
                handles,
                sessions: from.sessions,
                local: from.local,
                caller: from.caller,
                peer: from.peer,
                pedigree: from.pedigree,
                deadline,
                path: crate::host::in_place_path(),
                told: None,
                reply,
            })
            .map_err(|_| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        wait(&self.driver, answer, deadline).await
    }

    /// The admission of a call of `function` with `args`, `handles` and
    /// `from`, as [`effects::run`] asks for it, once or more. Each takes
    /// copies of the callables, which it gives back if the call never
    /// starts.
    pub(super) fn admits<'a>(
        &'a self,
        function: &'a str,
        args: &'a [Value],
        handles: &'a [Handle],
        from: &'a Origin,
        deadline: Deadline,
    ) -> impl effects::Admit + 'a {
        move || {
            let handles = handles.iter().map(Handle::duplicate).collect();
            let (function, args) = (function.to_string(), args.to_vec());
            self.admit_job(function, args, handles, from.clone(), deadline)
        }
    }

    /// Gives a call to this worker's functions, to start only when told,
    /// and waits until the worker admits it. Gives the call, admitted and
    /// unstarted, or the failure that ended it before, such as a refusal
    /// at the worker's limit. Nothing of the call ran then, and nothing of
    /// it changed. A call with an effect key is admitted so before it
    /// claims its key, so that such a refusal leaves the key's record as
    /// it was.
    pub(super) async fn admit_job(
        &self,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        from: Origin,
        deadline: Deadline,
    ) -> Result<Unstarted, Failure> {
        let (reply, answer) = oneshot::channel();
        let (admitted, was_admitted) = oneshot::channel();
        let (go, told) = oneshot::channel();
        self.jobs
            .send(Job::Call {
                function,
                args,
                handles,
                sessions: from.sessions,
                local: from.local,
                caller: from.caller,
                peer: from.peer,
                pedigree: from.pedigree,
                deadline,
                path: crate::host::in_place_path(),
                told: Some(Told { admitted, go: told }),
                reply,
            })
            .map_err(|_| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        match self.driver.within(deadline, was_admitted).await {
            Ok(Ok(())) => Ok(Unstarted {
                go,
                answer,
                driver: self.driver.clone(),
                deadline,
            }),
            // Ended before it was admitted, and its answer says why.
            Ok(Err(_)) => Err(match wait(&self.driver, answer, deadline).await {
                Err(f) => f,
                Ok(_) => Failure::new(FailureKind::Failed, "the call ran unadmitted"),
            }),
            Err(_) => Err(Failure::new(
                FailureKind::Timeout,
                "the deadline passed before the call started",
            )),
        }
    }

    /// Invokes a callable held by this worker, wherever it lives, for the
    /// call `parent` if there is one, or the call this task runs: what the
    /// callable does belongs to that call's tree. It ends by `deadline`.
    /// `reads` says whether the invoking call reads, so that its owner
    /// runs it only if it was minted in a call that reads.
    pub(crate) async fn invoke(
        self: &Arc<Self>,
        handle: &Handle,
        args: Value,
        handles: Vec<Handle>,
        parent: Option<Pedigree>,
        deadline: Deadline,
        reads: bool,
    ) -> Answer {
        let name = handle.name();
        if let Some(refused) = crate::callables::law_refusal(reads, name.local_id) {
            return Err(refused);
        }
        // Worker ids fit a signed integer. A local id uses all 64 bits, its
        // top bit the law it was minted with, so it goes as 8 bytes, big
        // endian.
        let owner = Value::Int(name.owner as i64);
        let local_id = Value::Bytes(name.local_id.to_be_bytes().to_vec());
        let named = [owner, local_id, args];
        let (pedigree, _root) = self.begin(parent, INVOKE, &named);
        let [_, _, args] = named;
        let (link, target) = match &handle.route {
            Route::Import(import) => (import.link.clone(), Target::Export(import.export)),
            Route::Named if name.owner != self.me() => {
                let link = self.member_link(name.owner).await.map_err(|f| {
                    Failure::new(
                        FailureKind::Unavailable,
                        format!("the owner of {name} is gone: {}", f.message),
                    )
                })?;
                (link, Target::Named(name.local_id))
            }
            // This worker's own callable runs here, whether its handle is
            // its own or names it, so that its invocation is a step of the
            // chain in place.
            Route::Own(_) | Route::Named => {
                return self
                    .invoke_local(
                        name.local_id,
                        args,
                        handles,
                        None,
                        deadline,
                        pedigree,
                        reads,
                    )
                    .await;
            }
        };
        link.invoke(target, args, handles, deadline, &pedigree, reads)
            .await
    }

    /// Runs one of this worker's own callables, as the invocation that
    /// `pedigree` names, for `peer` if it came on a link, and for a call
    /// that reads if `reads`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn invoke_local(
        &self,
        local_id: u64,
        args: Value,
        handles: Vec<Handle>,
        peer: Option<PeerId>,
        deadline: Deadline,
        pedigree: Pedigree,
        reads: bool,
    ) -> Answer {
        let _running = self.in_flight.enter();
        // An invocation from a call in place on this worker is a step of
        // that call's chain, as a call it makes is.
        let path = crate::host::in_place_path();
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(Job::Invoke {
                local_id,
                args,
                handles,
                peer,
                pedigree,
                deadline,
                reads,
                path,
                reply,
            })
            .map_err(|_| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        wait(&self.driver, answer, deadline).await
    }

    /// Answers an invocation that arrived on `link`: runs the callable, or
    /// passes the invocation on to the peer this worker has it from.
    pub(super) fn invoked(self: &Arc<Self>, link: &Arc<Link>, invoke: Invoke) {
        #[cfg(test)]
        self.invocations_received.fetch_add(1, Ordering::Relaxed);
        link.drain.owe();
        let handles = match link.resolve_all(&invoke.callables) {
            Ok(h) => h,
            Err(f) => return link.reply(invoke.id, Err(f)),
        };
        let fields = (invoke.request, invoke.root, invoke.mark);
        let reads = invoke.reads;
        let (pedigree, root) = match self.pedigree_of(link, fields) {
            Ok(p) => p,
            Err(f) => return link.reply(invoke.id, Err(f)),
        };
        let target = match invoke.target {
            Target::Export(e) => link.exports.lock().expect("exports lock").target(e),
            Target::Named(local) if link.is_member() => Ok(ExportTarget::Own(local)),
            Target::Named(_) => Err(Failure::new(
                FailureKind::Denied,
                "only workers of the service invoke callables by name",
            )),
        };
        let mesh = self.clone();
        let peer = link.peer;
        let owed = super::post::Owed::new(link, invoke.id);
        self.driver.spawn(async move {
            let waits = Duration::from_millis(invoke.deadline_ms);
            let deadline = mesh.driver.deadline(waits);
            let answer = match target {
                Err(f) => Err(f),
                Ok(ExportTarget::Own(local)) => {
                    mesh.invoke_local(
                        local,
                        invoke.args,
                        handles,
                        Some(peer),
                        deadline,
                        pedigree,
                        reads,
                    )
                    .await
                }
                Ok(ExportTarget::Proxy(import)) => {
                    let target = Target::Export(import.export);
                    (import.link)
                        .invoke(target, invoke.args, handles, deadline, &pedigree, reads)
                        .await
                }
                // A callable this worker lent by name to a peer outside
                // the group, which it invokes by name on its owner.
                Ok(ExportTarget::Named(name)) if name.owner == mesh.me() => {
                    mesh.invoke_local(
                        name.local_id,
                        invoke.args,
                        handles,
                        Some(peer),
                        deadline,
                        pedigree,
                        reads,
                    )
                    .await
                }
                Ok(ExportTarget::Named(name)) => match mesh.member_link(name.owner).await {
                    Ok(owner) => {
                        let target = Target::Named(name.local_id);
                        (owner.invoke(target, invoke.args, handles, deadline, &pedigree, reads))
                            .await
                    }
                    Err(f) => Err(Failure::new(
                        FailureKind::Unavailable,
                        format!("the owner of {name} is gone: {}", f.message),
                    )),
                },
            };
            drop(root);
            owed.answer(answer);
        });
    }
}

impl Link {
    /// Invokes a callable on the peer, as the invocation that `pedigree`
    /// names.
    async fn invoke(
        self: &Arc<Self>,
        target: Target,
        args: Value,
        handles: Vec<Handle>,
        deadline: Deadline,
        pedigree: &Pedigree,
        reads: bool,
    ) -> Answer {
        let callables = self.export_all(handles);
        let deadline_ms = remaining_ms(&self.driver, deadline);
        let (request, root, mark) = self.pedigree_fields(Some(pedigree));
        self.request(
            |id| {
                Frame::Invoke(Invoke {
                    id,
                    target,
                    args,
                    callables,
                    deadline_ms,
                    request,
                    root,
                    mark,
                    reads,
                })
            },
            None,
            deadline,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A named handle to one of this worker's own callables, invoked in a
    /// call in place, runs here as a step of that call's chain. So it goes
    /// to this worker's jobs with the chain's path, and never on a link,
    /// and an invocation that comes back to a callable on that path is a
    /// cycle.
    #[tokio::test]
    async fn a_named_own_callable_is_a_step_of_the_chain_in_place() {
        let (mesh, mut jobs) = super::super::tests::alone(Arc::new(PeerKey::generate().unwrap()));
        let local_id = 7;
        let named = Handle::named(crate::callables::CallableRef {
            owner: mesh.me(),
            local_id,
        });
        let path = vec!["p.f".to_string(), crate::host::invocation(local_id)];
        let invoking = mesh.clone();
        let invoked = mesh
            .driver
            .run(crate::host::with_path(path.clone(), async move {
                let deadline = invoking.driver.deadline(CALL_DEADLINE);
                let answer =
                    invoking.invoke(&named, Value::Null, Vec::new(), None, deadline, false);
                answer.await
            }));
        let job = jobs.recv().await.expect("the invocation comes to the jobs");
        let Job::Invoke {
            local_id: got,
            path: kept,
            ..
        } = &job
        else {
            panic!("an invocation, not {job:?}");
        };
        assert_eq!((*got, kept), (local_id, &path));
        let refused = crate::host::refusal(&job).expect("it comes back to its path");
        assert!(
            matches!(refused.local, Some(crate::wire::Local::Cycle(_))),
            "{refused:?}"
        );
        assert_eq!(mesh.invocations_received.load(Ordering::Relaxed), 0);
        let Job::Invoke { reply, .. } = job else {
            unreachable!()
        };
        let _ = reply.send(Err(refused));
        assert!(invoked.join().await.expect("it ends").is_err());
    }
}
