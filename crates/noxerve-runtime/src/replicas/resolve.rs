//! Resolving the register keys of a worker that lost its state: each
//! replica finds out which set it belongs to and what it held there, then
//! the key's epoch counter recovers on that set.
//!
//! Every key listed as the worker caught up is resolved at once, a few at a
//! time, whether or not a request asks for it: until then its replica
//! counts for nothing, and one more loss in its set could stop the key.

use std::collections::VecDeque;

use super::*;

/// How many keys this worker resolves at a time.
const AT_ONCE: usize = 16;

/// How many times a replica that was never pinned asks again whether a set
/// is the key's. The next request that names the set starts over.
const ASK_AGAIN: u32 = 3;

impl Replicas {
    /// The register keys whose replica or epoch counter does not know yet
    /// what it answered before this worker lost its state, and the holds
    /// whose voter does not.
    pub(crate) fn unresolved(&self, mesh: &Mesh) -> usize {
        let keys = self.unresolved.lock().expect("unresolved lock").len();
        keys + mesh.holds.values().filter(|h| h.is_unresolved()).count()
    }

    /// What is unresolved, for a failing test's report.
    #[cfg(test)]
    pub(crate) fn open(&self, mesh: &Mesh) -> Vec<String> {
        let keys = self.unresolved.lock().expect("unresolved lock").clone();
        let busy = self.restoring.lock().expect("restoring lock").clone();
        let registers = self.registers.lock().expect("registers lock");
        let keys = keys.iter().map(|k| {
            let replicas = registers.get(k).map(|r| (&r.register, &r.counter));
            format!("{k:?}, resolving {}: {replicas:?}", busy.contains(k))
        });
        let holds = mesh.holds.iter().filter(|(_, h)| h.is_unresolved());
        keys.chain(holds.map(|(name, h)| format!("the hold {name} on {:?}", h.pinned_set())))
            .collect()
    }

    /// Whether this worker is restored ([`crate::Worker::restored`]).
    pub(crate) fn restored(&self) -> tokio::sync::watch::Receiver<bool> {
        self.restored_now.subscribe()
    }

    /// Tells the program once this worker is restored. Called after each
    /// step that may be the last one. Once it is, it stays so: a key is
    /// unresolved only if it was listed after a loss, and it is listed
    /// before whoever named it counts as heard.
    pub(crate) fn note_restored(&self, mesh: &Mesh) {
        let heard = mesh.pins(|p| p.is_settled() && p.unheard().is_empty());
        if heard && self.unresolved(mesh) == 0 && !self.restored_now.send_replace(true) {
            mesh.restored();
        }
    }

    /// Notes whether the replicas of key `k` are resolved.
    pub(super) fn note_resolved(&self, k: &RegisterKey, r: &KeyReplicas) {
        let open = r.register.is_recovering() || r.counter.is_recovering();
        if !open && !self.lost_before.load(Ordering::Relaxed) {
            return;
        }
        let mut unresolved = self.unresolved.lock().expect("unresolved lock");
        match open {
            true => {
                self.lost_before.store(true, Ordering::Relaxed);
                unresolved.insert(k.clone());
            }
            false => {
                unresolved.remove(k);
            }
        }
    }

    /// Resolves every key that is not, in tasks.
    pub(crate) fn resolve_all(&self, mesh: &Arc<Mesh>) {
        let open: VecDeque<RegisterKey> = {
            let unresolved = self.unresolved.lock().expect("unresolved lock");
            unresolved.iter().cloned().collect()
        };
        let tasks = AT_ONCE.min(open.len());
        let open = Arc::new(Mutex::new(open));
        for _ in 0..tasks {
            let (mesh, open) = (mesh.clone(), open.clone());
            mesh.driver.clone().spawn(async move {
                loop {
                    let next = open.lock().expect("open keys lock").pop_front();
                    let Some(k) = next else { return };
                    if mesh.state.restores(&k) {
                        mesh.state.resolve_key(&mesh, &k).await;
                    }
                }
            });
        }
    }

    /// Resolves key `k`, in a task, unless one runs already.
    pub(super) fn resolve(&self, mesh: &Arc<Mesh>, k: &RegisterKey) {
        if !self.restores(k) {
            return;
        }
        let (mesh, k) = (mesh.clone(), k.clone());
        mesh.driver.clone().spawn(async move {
            mesh.state.resolve_key(&mesh, &k).await;
        });
    }

    /// Marks key `k` as being resolved; false if it already is.
    fn restores(&self, k: &RegisterKey) -> bool {
        let mut restoring = self.restoring.lock().expect("restoring lock");
        restoring.insert(k.clone())
    }

    /// Resolves the replicas of key `k`, which [`restores`](Self::restores)
    /// marked. Ends early only if this worker stops, or cannot store what
    /// it found: the next request for the key starts again then.
    async fn resolve_key(&self, mesh: &Arc<Mesh>, k: &RegisterKey) {
        if let Some(found) = self.find(mesh, k).await {
            self.settle(mesh, k, |r| {
                if r.register.is_recovering() {
                    r.register.recover(&found);
                }
            })
            .await;
            self.answer_waiting(mesh, Some(k));
        }
        let set = {
            let registers = self.registers.lock().expect("registers lock");
            registers
                .get(k)
                .filter(|r| !r.register.is_recovering() && r.counter.is_recovering())
                .map(|r| r.register.set().to_vec())
        };
        if let Some(set) = set {
            // The counter counts on the key's set, which is known now. On a
            // set that does not hold this worker it never answered: sets
            // only grow.
            let found = match set.contains(&self.me) {
                true => self.find_epoch(mesh, k, set).await,
                false => Some(EpochDurable::default()),
            };
            if let Some(found) = found {
                self.settle(mesh, k, |r| {
                    r.counter.recover(&found);
                    raise(r);
                })
                .await;
            }
        }
        self.restoring.lock().expect("restoring lock").remove(k);
        self.note_restored(mesh);
    }

    /// Changes the replicas of `k` with `step`, and stores them.
    async fn settle(&self, mesh: &Arc<Mesh>, k: &RegisterKey, step: impl FnOnce(&mut KeyReplicas)) {
        let turn = self.turn(k);
        let _turn = turn.lock().await;
        let before = self.key_replicas(k);
        let mut next = before.clone();
        step(&mut next);
        if next.register != before.register || next.counter != before.counter {
            self.commit(mesh, k, next).await;
        }
    }

    /// Reads what the register replica of `k` is to hold; `None` if it
    /// knows already, knows no set to read, or this worker stops.
    async fn find(&self, mesh: &Arc<Mesh>, k: &RegisterKey) -> Option<RegisterDurable<Vec<u8>>> {
        let replica = {
            let registers = self.registers.lock().expect("registers lock");
            registers.get(k)?.register.clone()
        };
        if !replica.is_recovering() || replica.set().is_empty() {
            return None;
        }
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        // A worker heard since may have named another first set: each round
        // takes that in.
        let started = register::Recovery::start(self.me, &replica, op_no);
        self.read(mesh, k, op_no, started, None).await
    }

    /// Asks, in a task, the members of `set` whether it is the set of key
    /// `k`, for a replica that was never pinned and refused it: this worker
    /// did not see the key's first use, and learned of other workers since,
    /// so placement gives it another set than it gave then. Once a quorum of
    /// `set` belongs to it, the replica does too. Without this the key's
    /// set would have one member fewer than it counts on.
    pub(super) fn confirm(&self, mesh: &Arc<Mesh>, k: &RegisterKey, set: &[WorkerId]) {
        if !set.contains(&self.me) || !self.restores(k) {
            return;
        }
        let (mesh, k, set) = (mesh.clone(), k.clone(), set.to_vec());
        mesh.driver.clone().spawn(async move {
            let this = &mesh.state;
            let op_no = this.next.fetch_add(1, Ordering::Relaxed) + 1;
            let started = register::Recovery::confirm(this.me, this.incarnation, set, op_no);
            let found = this.read(&mesh, &k, op_no, started, Some(ASK_AGAIN)).await;
            if let Some(found) = found {
                this.settle(&mesh, &k, |r| {
                    if r.register.set().is_empty() {
                        r.register.recover(&found);
                    }
                })
                .await;
            }
            this.restoring.lock().expect("restoring lock").remove(&k);
        });
    }

    /// The other first sets that workers named for key `k`, whose replica
    /// recovers.
    fn rivals(&self, k: &RegisterKey) -> Vec<Vec<WorkerId>> {
        let registers = self.registers.lock().expect("registers lock");
        let key = registers.get(k);
        key.map_or_else(Vec::new, |r| r.register.rivals().to_vec())
    }

    /// Runs a recovery that started as operation `op_no` until it ends, or
    /// until it asked `again` times without ending, if that is given.
    async fn read(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        op_no: u64,
        (mut recovery, out): (register::Recovery<Vec<u8>>, Outgoing<Vec<u8>>),
        mut again: Option<u32>,
    ) -> Option<RegisterDurable<Vec<u8>>> {
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx);
        let send = |set: &[WorkerId], out: Outgoing<Vec<u8>>| {
            self.learn(mesh, set);
            for (to, request) in out {
                mesh.send_state(
                    to,
                    StateFrame {
                        name: k.0.clone(),
                        message: StateMessage::RegisterRequest {
                            key: k.1.clone(),
                            set: set.to_vec(),
                            request: request_to_wire(request),
                        },
                    },
                );
            }
        };
        send(recovery.set(), out);
        let found = loop {
            if let Some(found) = recovery.done() {
                break Some(found);
            }
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => {
                        let out = recovery.handle(from, reply);
                        send(recovery.set(), out);
                    }
                    None => break None,
                },
                on = mesh.ticks(RESEND_TICKS) => {
                    if !on || again == Some(0) {
                        break None;
                    }
                    again = again.map(|n| n - 1);
                    for set in self.rivals(k) {
                        recovery.name(&set);
                    }
                    send(recovery.set(), recovery.resend());
                }
            }
        };
        self.operations
            .lock()
            .expect("operations lock")
            .remove(&op_no);
        found
    }

    /// Reads what the epoch counter replica of `k` is to hold from the
    /// others of `set`, the key's set; `None` if this worker stops.
    async fn find_epoch(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        set: Vec<WorkerId>,
    ) -> Option<EpochDurable> {
        let config = register::Config::majority(set).ok()?;
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut recovery, out) = Recovery::start(self.me, self.incarnation, config, op_no);
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .insert(op_no, tx);
        let send = |out: Vec<(WorkerId, epoch::EpochRequest)>| {
            for (to, request) in out {
                self.send_epoch(mesh, &k.0, &k.1, to, request);
            }
        };
        send(out);
        let found = loop {
            if let Some(found) = recovery.done() {
                break Some(found.clone());
            }
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => recovery.handle(from, reply),
                    None => break None,
                },
                on = mesh.ticks(RESEND_TICKS) => match on {
                    true => send(recovery.resend()),
                    false => break None,
                },
            }
        };
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .remove(&op_no);
        found
    }
}
