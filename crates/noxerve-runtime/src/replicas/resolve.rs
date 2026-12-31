//! Resolving the register keys of a worker that lost its state: each
//! replica finds out which set it belongs to and what it held there, then
//! the key's epoch counter recovers on that set.
//!
//! Every key listed as the worker caught up is resolved at once, a few at a
//! time, whether or not a request asks for it: until then its replica
//! counts for nothing, and one more loss in its set could stop the key.
//!
//! A replica that cannot tell whether it belonged to a first set
//! (`noxerve_replication::sets`) waits for what the others take. This
//! worker then reads the key as any client does, which settles the key on
//! one set if enough others can agree on one. If that does not help, the
//! replica looks again when a request for the key comes in, when a worker
//! heard since names another set, and when the view changes.

use std::collections::VecDeque;

use super::*;
use crate::hold::NamedSet;

/// How many keys this worker resolves at a time.
pub(crate) const AT_ONCE: usize = 16;

/// What a person can do for a worker that is gone for good.
const REPLACE: &str = "replace a worker that is gone for good by a worker with its peer key \
                       and an empty data directory";

/// How the reading of what a register replica is to hold went.
enum Read {
    Found(Box<RegisterDurable<Vec<u8>>>),
    /// Everyone answered, and nobody knows the key's set.
    Stuck,
    /// It ended before that.
    Ended,
}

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
                        mesh.state.resolve_key(&mesh, &k, true).await;
                    }
                }
            });
        }
    }

    /// Resolves again what is not resolved, after the view changed: a worker
    /// that came back may know more.
    pub(crate) fn look_again(&self, mesh: &Arc<Mesh>) {
        if self.lost_before.load(Ordering::Relaxed) && mesh.pins(|p| !p.is_catching_up()) {
            self.resolve_all(mesh);
        }
        for hold in mesh.holds.values() {
            hold.look_again(mesh);
        }
    }

    /// Resolves key `k`, in a task, unless one runs already: a request for
    /// it came in, so others use the key, and this worker need not.
    pub(super) fn resolve(&self, mesh: &Arc<Mesh>, k: &RegisterKey) {
        if !self.restores(k) {
            return;
        }
        let (mesh, k) = (mesh.clone(), k.clone());
        mesh.driver.clone().spawn(async move {
            mesh.state.resolve_key(&mesh, &k, false).await;
        });
    }

    /// Marks key `k` as being resolved; false if it already is.
    fn restores(&self, k: &RegisterKey) -> bool {
        let mut restoring = self.restoring.lock().expect("restoring lock");
        restoring.insert(k.clone())
    }

    /// Resolves the replicas of key `k`, which [`restores`](Self::restores)
    /// marked. If nobody can tell its set, this worker `uses` the key as a
    /// client, if asked to, and looks again. Ends early only if this worker
    /// stops, cannot store what it found, or cannot tell the key's set: the
    /// next request for the key starts again then.
    async fn resolve_key(&self, mesh: &Arc<Mesh>, k: &RegisterKey, uses: bool) {
        let mut read = self.find(mesh, k).await;
        if uses && matches!(read, Read::Stuck) {
            // Whatever comes of it, the others may have settled the key.
            let _ = self.get(mesh, &k.0, &k.1).await;
            read = self.find(mesh, k).await;
        }
        if let Read::Found(found) = read {
            // The epoch counter may have answered on a set that the key was
            // never on: it counts there before that set is forgotten.
            let mut counted = None;
            if found.set.is_empty() {
                counted = match self.told(k) {
                    Some(set) => self.find_epoch(mesh, k, set).await,
                    None => Some(EpochDurable::default()),
                };
            }
            self.settle(mesh, k, |r| {
                if r.register.is_recovering() && (!found.set.is_empty() || counted.is_some()) {
                    r.register.recover(&found);
                    if let Some(epoch) = counted.as_ref().filter(|_| r.counter.is_recovering()) {
                        r.counter.recover(epoch);
                        raise(r);
                    }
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

    /// Reads what the register replica of `k` is to hold; nothing if it
    /// knows already or knows no set to read.
    async fn find(&self, mesh: &Arc<Mesh>, k: &RegisterKey) -> Read {
        let replica = {
            let registers = self.registers.lock().expect("registers lock");
            registers.get(k).map(|r| r.register.clone())
        };
        let Some(replica) = replica.filter(|r| r.is_recovering() && !r.set().is_empty()) else {
            return Read::Ended;
        };
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        // A worker heard since may have named another first set: each round
        // takes that in.
        let placed = self.placed_first(mesh, k, &replica);
        let started = register::Recovery::start(self.me, &replica, &placed, op_no);
        self.read(mesh, k, op_no, started, false).await
    }

    /// The first set that placement gives key `k` over everyone this worker
    /// knows, with the members of the sets its `replica` was told of.
    fn placed_first(
        &self,
        mesh: &Mesh,
        k: &RegisterKey,
        replica: &RegisterReplica<Vec<u8>>,
    ) -> Vec<WorkerId> {
        let told = replica
            .set()
            .iter()
            .chain(replica.rivals().iter().flatten());
        let told: Vec<WorkerId> = told.copied().collect();
        self.agreed_set(mesh, &k.0, &k.1, &told)
    }

    /// Asks, in a task, the members of `set` whether it is the set of key
    /// `k`, for a replica that refused it and
    /// [may go over](RegisterReplica::may_go_over): this worker did not see
    /// the key's first use, and learned of other workers since, so placement
    /// gives it another set than it gave then; or it took a set that too few
    /// others took. Once a quorum of `set` belongs to it, the replica does
    /// too. Without this the key's set would have one member fewer than it
    /// counts on.
    ///
    /// It may ask before the others took the set, so a request that comes in
    /// while it asks makes it ask once more. It asks until it can tell, or
    /// until each member it waits for is out of the view; the next request
    /// that names the set starts again then.
    pub(super) fn confirm(&self, mesh: &Arc<Mesh>, k: &RegisterKey, set: &[WorkerId]) {
        if !set.contains(&self.me) || !self.may_go_over(k) {
            return;
        }
        let mut confirming = self.confirming.lock().expect("confirming lock");
        if let Some(next) = confirming.get_mut(k) {
            *next = Some(set.to_vec());
            return;
        }
        confirming.insert(k.clone(), None);
        drop(confirming);
        let (mesh, k, set) = (mesh.clone(), k.clone(), set.to_vec());
        mesh.driver.clone().spawn(async move {
            let mut next = Some(set);
            while let Some(set) = next {
                mesh.state.confirm_once(&mesh, &k, set).await;
                let mut confirming = mesh.state.confirming.lock().expect("confirming lock");
                next = confirming.get_mut(&k).and_then(Option::take);
                if next.is_none() {
                    confirming.remove(&k);
                }
            }
        });
    }

    async fn confirm_once(&self, mesh: &Arc<Mesh>, k: &RegisterKey, set: Vec<WorkerId>) {
        if !self.may_go_over(k) {
            return;
        }
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let started = register::Recovery::confirm(self.me, self.incarnation, set, op_no);
        if let Read::Found(found) = self.read(mesh, k, op_no, started, true).await {
            self.settle(mesh, k, |r| {
                if r.register.may_go_over() {
                    r.register.recover(&found);
                }
            })
            .await;
        }
    }

    /// An operation of this worker completed on `set`, which grew from
    /// `from` (empty for a first set), so a quorum of it belongs to the key.
    /// A replica of this worker pinned to another first set, on which it
    /// holds no value and no seal, goes over: as a member of `set` once a
    /// quorum confirms it, or else as a replica outside it that names it,
    /// and the set it grew from. From then on it grants no other first set.
    /// It is one write of the replica's record, made only where a stray set
    /// was pinned.
    pub(super) async fn used_on(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        set: &[WorkerId],
        from: &[WorkerId],
    ) {
        let stray = {
            let registers = self.registers.lock().expect("registers lock");
            registers.get(k).is_some_and(|r| {
                let pinned = r.register.set();
                !pinned.is_empty() && pinned != set && r.register.may_go_over()
            })
        };
        if !stray {
            return;
        }
        if set.contains(&self.me) {
            self.confirm(mesh, k, set);
            return;
        }
        let (me, incarnation) = (self.me, self.incarnation);
        self.settle(mesh, k, |r| {
            if r.register.may_go_over() && r.register.set() != set {
                r.register = RegisterReplica::learned(me, set, from, false, incarnation);
            }
        })
        .await;
    }

    fn may_go_over(&self, k: &RegisterKey) -> bool {
        let registers = self.registers.lock().expect("registers lock");
        (registers.get(k)).is_none_or(|r| r.register.may_go_over())
    }

    /// What a program is told of an operation that too few replicas
    /// answered by its deadline, with the key's set and how many of it
    /// answered. A worker that has not caught up waits for workers it asked,
    /// any of which may be the only one that knows the set of a key: the key
    /// is unavailable until they answer, or until a person replaces those
    /// gone for good, and the program is told so.
    pub(super) fn no_majority(
        &self,
        mesh: &Mesh,
        name: &str,
        set: &[WorkerId],
        answered: &BTreeSet<WorkerId>,
    ) -> Failure {
        let of_set = set.iter().filter(|w| answered.contains(w)).count();
        let so = format!(
            "{of_set} of the {} replicas of [state.{name}] answered, and {} make a majority of its set {set:?}",
            set.len(),
            set.len() / 2 + 1,
        );
        match self.awaits_catch_up(mesh) {
            Some(why) => Failure::new(FailureKind::Unavailable, format!("{so}: {why}")),
            None => Failure::new(FailureKind::Timeout, so),
        }
    }

    /// Whether this worker's catch-up cannot end with the workers in its
    /// view: its first view is complete, and the catch-up waits for a
    /// worker out of that view, which can answer only once it is back. One
    /// that answered only in part completes its answer by a push, and one
    /// not yet in a first view that is still forming may enter it: neither
    /// keeps the catch-up from ending.
    pub(crate) fn catch_up_cannot_end(&self, mesh: &Mesh) -> bool {
        let view = mesh.view();
        let away = |w: &WorkerId| !view.members().contains(w);
        let cannot = |p: &crate::machines::pins::Pins| {
            p.is_catching_up() && p.is_view_complete() && p.awaited().iter().any(away)
        };
        mesh.pins(cannot)
    }

    /// The workers that this worker's catch-up waits for, once each of
    /// them is out of its view, its last link closed, or it answered only
    /// in part, as it waits for others itself: none while it has caught
    /// up, or waits for a worker that is up and answers soon.
    pub(crate) fn catch_up_blocked(&self, mesh: &Mesh) -> Vec<WorkerId> {
        let view = mesh.view();
        let blocked = |p: &crate::machines::pins::Pins| {
            let (awaited, partly) = (p.awaited(), p.cannot_answer());
            let stuck = |w: &WorkerId| !view.members().contains(w) || partly.contains(w);
            (p.is_catching_up() && awaited.iter().all(stuck)).then_some(awaited)
        };
        mesh.pins(blocked).unwrap_or_default()
    }

    /// Why a key is unavailable while this worker has not caught up, if it
    /// has not.
    fn awaits_catch_up(&self, mesh: &Mesh) -> Option<String> {
        let workers = mesh.pins(|p| p.is_catching_up().then(|| p.awaited()))?;
        (!workers.is_empty()).then(|| {
            format!(
                "unavailable until workers {workers:?} answer this worker's catch-up, since one \
                 of them may be the only one that knows a key's replicas; {REPLACE}"
            )
        })
    }

    /// What a program is told of operation `op`, which did not end by its
    /// deadline. If a majority of its set answered, others contended, and
    /// time ran out. If not, the set cannot answer: the key is unavailable
    /// until a majority does, and the program is told which members do not
    /// and why: down (out of this worker's view), up and silent (catching
    /// up, or recovering), or pinned to another set.
    pub(super) fn unanswered(&self, mesh: &Mesh, name: &str, op: &Operation<Vec<u8>>) -> Failure {
        let set = op.config().replicas();
        let register::Standing {
            answered,
            pinned,
            quiet,
        } = op.standing();
        if answered.len() > set.len() / 2 {
            let why = format!(
                "a majority of the replicas of [state.{name}] answered, and others' operations \
                 on the key kept this one from ending in time"
            );
            return Failure::new(FailureKind::Timeout, why);
        }
        if let Some(why) = self.awaits_catch_up(mesh) {
            return Failure::new(FailureKind::Unavailable, why);
        }
        let view = mesh.view();
        let (down, silent): (Vec<WorkerId>, Vec<WorkerId>) =
            quiet.iter().partition(|w| !view.members().contains(w));
        let mut parts = Vec::new();
        if !down.is_empty() {
            parts.push(format!("workers {down:?} are down"));
        }
        if !silent.is_empty() {
            parts.push(format!(
                "workers {silent:?} do not answer: they catch up or recover"
            ));
        }
        for (w, other) in pinned {
            parts.push(format!("worker {w} is pinned to the set {other:?}"));
        }
        Failure::new(
            FailureKind::Unavailable,
            format!(
                "unavailable until a majority of the set {set:?} of [state.{name}] answers: {}; \
                 {REPLACE}",
                parts.join(", ")
            ),
        )
    }

    /// Waits until the view shows that fewer than a majority of `set`, this
    /// worker counted in, are up: the set cannot answer then, until some of
    /// them come back. Gives what the program is told, which names those
    /// out of the view.
    pub(super) async fn out_of_reach(&self, mesh: &Mesh, name: &str, set: &[WorkerId]) -> Failure {
        self.out_of_reach_of(mesh, name, set, false).await
    }

    /// As [`out_of_reach`](Self::out_of_reach), for a worker that leaves
    /// and hands its keys over: a member out of its reach (section 9.2)
    /// counts as down too, and this worker counts out of `set` if `me_out`.
    pub(super) async fn out_of_reach_of(
        &self,
        mesh: &Mesh,
        name: &str,
        set: &[WorkerId],
        leaves: bool,
    ) -> Failure {
        self.out_of_reach_by(mesh, name, set, leaves, leaves).await
    }

    /// The wait of [`out_of_reach_of`](Self::out_of_reach_of), with members
    /// out of reach counted as down if `by_reach`, and this worker counted
    /// out of `set` if `me_out`.
    pub(super) async fn out_of_reach_by(
        &self,
        mesh: &Mesh,
        name: &str,
        set: &[WorkerId],
        me_out: bool,
        by_reach: bool,
    ) -> Failure {
        let leaves = me_out || by_reach;
        let down = self
            .when_viewed(mesh, |members| {
                let away = |w: &WorkerId| {
                    by_reach
                        && mesh
                            .with_membership(|m| m.is_out_of_reach(*w))
                            .unwrap_or(true)
                };
                let out = |w: &WorkerId| *w != self.me && (!members.contains(w) || away(w));
                let down: Vec<WorkerId> = set.iter().copied().filter(out).collect();
                let me = usize::from(me_out && set.contains(&self.me));
                (set.len() - down.len() - me <= set.len() / 2).then_some(down)
            })
            .await;
        if leaves {
            return Failure::new(
                FailureKind::Unavailable,
                format!(
                    "this worker leaves, and the set {set:?} of [state.{name}] has no majority \
                     without it: workers {down:?} are out of its view or its reach"
                ),
            );
        }
        Failure::new(
            FailureKind::Unavailable,
            format!(
                "unavailable until a majority of the set {set:?} of [state.{name}] is up: \
                 workers {down:?} are out of this worker's view; {REPLACE}"
            ),
        )
    }

    /// Waits until `ends` gives something for the members of the view: it
    /// is asked now, and again each time the view changes.
    pub(super) async fn when_viewed<T>(
        &self,
        mesh: &Mesh,
        ends: impl Fn(&[WorkerId]) -> Option<T>,
    ) -> T {
        loop {
            let changed = self.viewed.notified();
            let mut changed = std::pin::pin!(changed);
            // Before the view is read, so that a change in between is not
            // missed.
            changed.as_mut().enable();
            if let Some(end) = ends(mesh.view().members()) {
                return end;
            }
            changed.await;
        }
    }

    /// The widest first set that holds this worker, of those its replica of
    /// `k`, which recovers, was told of.
    fn told(&self, k: &RegisterKey) -> Option<Vec<WorkerId>> {
        let registers = self.registers.lock().expect("registers lock");
        let r = &registers.get(k)?.register;
        let told = r.rivals().iter().map(Vec::as_slice).chain([r.set()]);
        let mine = told.filter(|set| set.contains(&self.me));
        mine.max_by_key(|set| set.len()).map(<[WorkerId]>::to_vec)
    }

    /// The sets that workers named for key `k` so far, each with the one it
    /// grew from, and the first set that placement gives with their members.
    /// None if its replica does not recover, or knows one first set alone.
    fn named(&self, mesh: &Mesh, k: &RegisterKey) -> (Vec<NamedSet>, Vec<WorkerId>) {
        let replica = {
            let registers = self.registers.lock().expect("registers lock");
            registers.get(k).map(|r| r.register.clone())
        };
        let Some(r) = replica.filter(RegisterReplica::is_recovering) else {
            return (Vec::new(), Vec::new());
        };
        let firsts = r.rivals().iter().map(|set| (set.clone(), Vec::new()));
        let mut named: Vec<NamedSet> = firsts.collect();
        let from = &r.durable().from;
        if !from.is_empty() {
            named.push((r.set().to_vec(), from.clone()));
        }
        let placed = match named.is_empty() {
            true => Vec::new(),
            false => self.placed_first(mesh, k, &r),
        };
        (named, placed)
    }

    /// Runs a recovery that started as operation `op_no` until it ends or is
    /// stuck, or, if it `ends_on_view`, until each member it waits for is
    /// out of the view.
    async fn read(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        op_no: u64,
        (mut recovery, out): (register::Recovery<Vec<u8>>, Outgoing<Vec<u8>>),
        ends_on_view: bool,
    ) -> Read {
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
                break Read::Found(Box::new(found));
            }
            if recovery.is_stuck() {
                break Read::Stuck;
            }
            let awaited: Vec<WorkerId> = match ends_on_view {
                true => recovery.resend().into_iter().map(|(w, _)| w).collect(),
                false => Vec::new(),
            };
            let gone = |members: &[WorkerId]| {
                let out = |w: &WorkerId| !members.contains(w);
                awaited.iter().all(out).then_some(())
            };
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => {
                        let out = recovery.handle(from, reply);
                        send(recovery.set(), out);
                    }
                    None => break Read::Ended,
                },
                () = async {
                    match ends_on_view {
                        true => self.when_viewed(mesh, gone).await,
                        false => std::future::pending().await,
                    }
                } => break Read::Ended,
                on = mesh.ticks(RESEND_TICKS) => {
                    if !on {
                        break Read::Ended;
                    }
                    let (named, placed) = self.named(mesh, k);
                    for (set, from) in named {
                        recovery.name(&set, &from, &placed);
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
        let members = config.replicas().to_vec();
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut recovery, out) = Recovery::start(self.me, self.incarnation, config, op_no);
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .insert(op_no, tx);
        let send = |out: Vec<(WorkerId, epoch::EpochRequest)>| {
            for (to, request) in out {
                self.send_epoch(mesh, &k.0, &k.1, &members, to, request);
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use super::*;
    use crate::Worker;
    use crate::sim::World;
    use crate::wire::{Frame, RegisterAnswer};

    /// Starts the worker of `machine`, with one register `r`, joining
    /// through `joins`.
    async fn start(world: &World, machine: u64, joins: &[u64]) -> Worker {
        let key = World::key(machine);
        let home = world.home(machine, &key);
        let mut builder = Worker::builder("org.example.strays")
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .register("r")
            .driver(home.driver());
        for other in joins {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        builder.start().await.expect("a start")
    }

    /// Waits, a minute of the world's time at most, until `holds`.
    async fn until(world: &World, what: &str, holds: impl Fn() -> bool) {
        for _ in 0..600 {
            if holds() {
                return;
            }
            world.sleep(Duration::from_millis(100)).await;
        }
        panic!("not within a minute: {what}");
    }

    /// Pins the replica of `k` on `worker` to `set`, empty.
    async fn pin(worker: &Worker, k: &RegisterKey, set: &[WorkerId]) {
        let (mesh, me) = (worker.mesh(), worker.id());
        let incarnation = mesh.state.incarnation;
        let learned = RegisterReplica::learned(me, set, &[], false, incarnation);
        mesh.state.settle(mesh, k, |r| r.register = learned).await;
    }

    /// Worker 3's replica of a key is pinned to a stray first set, of
    /// workers 2 and 3, and holds nothing; workers 1 and 2 are pinned to
    /// the three. Worker 3 asks them whether the key is on the three, and
    /// their answers come only after some rounds: it waits for them, as
    /// both stay in its view, and then goes over to the three.
    #[test]
    fn a_replica_that_confirms_a_set_waits_for_answers_that_come_late() {
        let world = World::new(0);
        world.run({
            let world = world.clone();
            async move {
                let one = start(&world, 1, &[]).await;
                let two = start(&world, 2, &[1]).await;
                let three = start(&world, 3, &[1, 2]).await;
                let all = [&one, &two, &three];
                let whole = || {
                    all.iter()
                        .all(|w| w.peers().len() == 3 && !w.is_catching_up())
                };
                until(&world, "the three see each other", whole).await;
                let k = ("r".to_string(), b"k".to_vec());
                let mut three_of = all.map(|w| w.id()).to_vec();
                three_of.sort_unstable();
                let mut stray = vec![two.id(), three.id()];
                stray.sort_unstable();
                pin(&one, &k, &three_of).await;
                pin(&two, &k, &three_of).await;
                pin(&three, &k, &stray).await;

                let held = Arc::new(AtomicBool::new(false));
                world.hold({
                    let held = held.clone();
                    move |from, to, frame| {
                        let record = matches!(
                            frame,
                            Frame::State(StateFrame {
                                message: StateMessage::RegisterReply { reply, .. },
                                ..
                            }) if matches!(reply.answer, RegisterAnswer::Record { .. })
                        );
                        let holds = to == 3 && from != 3 && record;
                        if holds {
                            held.store(true, Ordering::Relaxed);
                        }
                        holds
                    }
                });
                let mesh = three.mesh();
                mesh.state.confirm(mesh, &k, &three_of);
                until(&world, "an answer is held", || held.load(Ordering::Relaxed)).await;
                world.sleep(Duration::from_secs(2)).await;
                world.hold(|_, _, _| false);
                world.pass(1, 3);
                world.pass(2, 3);
                let on = || mesh.state.replica_of("r", b"k").map(|r| r.set().to_vec());
                until(&world, "worker 3 went over", || {
                    on() == Some(three_of.clone())
                })
                .await;
            }
        });
    }

    /// A replica pinned alone to a stray first set goes over to a set that
    /// grew, outside it, that an operation completed on: it names that set
    /// and the one it grew from, as the replicas of the set do.
    #[test]
    fn a_stray_replica_names_where_the_set_it_goes_over_to_grew_from() {
        let world = World::new(0);
        let key = World::key(1);
        let home = world.home(1, &key);
        world.run(async move {
            let worker = Worker::builder("org.example.strays")
                .key(key)
                .admit_any()
                .listen("quic://127.0.0.1:1")
                .register("r")
                .driver(home.driver())
                .start()
                .await
                .expect("a start");
            let read = worker.register("r").unwrap().get(b"k").await;
            assert!(matches!(read, Ok(None)), "{read:?}");
            let (mesh, me) = (worker.mesh(), worker.id());
            let stray = mesh.state.replica_of("r", b"k").unwrap();
            assert_eq!(stray.set(), [me]);
            let (grown, from) = ([1, 2, 3], [1, 2]);
            assert!(!grown.contains(&me));
            let k = ("r".to_string(), b"k".to_vec());
            mesh.state.used_on(mesh, &k, &grown, &from).await;
            let replica = mesh.state.replica_of("r", b"k").unwrap();
            assert_eq!(replica.set(), grown);
            assert_eq!(replica.durable().from, from);
        });
    }
}
