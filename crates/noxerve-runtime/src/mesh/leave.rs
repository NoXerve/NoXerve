//! A worker that leaves: from the moment it starts to leave it takes no
//! more writes, and it closes its links once one worker that stays holds
//! the maps it holds, or once there is none. [`machines::leave`] decides;
//! this carries it out over the worker's links.
//!
//! From then on the start is over: it takes no link and acts on no frame,
//! and writes nothing to its data directory, so that a later start of the
//! worker is the only one that acts.
//!
//! A start that a later one passed ([`starts`]) ends like one that crashes:
//! it takes no more writes either, and hands nothing over.

use noxerve_replication::map::{Delta, Digest};

use super::*;
use crate::machines::leave::{Input, Output};
use crate::replicas::{to_entries, wire_size};
use crate::wire::{MapEntry, StateFrame, StateMessage};

/// The most bytes of entries one frame carries to the worker that takes
/// them over. An entry larger than that has a frame of its own.
const PIECE: usize = 256 * 1024;

/// What became of what only a worker that left held: the `map` entries,
/// its register replicas, and the complete answers it owed to workers
/// that catch up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// A worker that stays holds everything this worker held, or this
    /// worker held nothing; each register key whose set holds this worker
    /// has a majority of its set without it that holds its value; and it
    /// owed no catch-up an answer.
    Complete,
    /// No worker that stays was found to hold everything this worker held
    /// (it was alone, the others left too, or none could be reached), or a
    /// register key's set has no majority without it, or a catch-up still
    /// waited for its complete answer, and it left with no goodbye. What
    /// only this worker held is gone, and such a key stays unavailable.
    Incomplete,
}

/// One attempt with a worker: what it is asked, all of it on one link.
struct Attempt {
    /// The link.
    link: Arc<Link>,
    /// The questions, by number: the map, and what the answer showed the
    /// worker to lack.
    questions: BTreeMap<u64, (String, Delta)>,
}

/// The worker's leave, as far as it has come.
#[derive(Default)]
pub(crate) struct Leaving {
    begun: AtomicBool,
    /// The attempts, by number.
    asked: Mutex<BTreeMap<u64, Attempt>>,
    /// Told whether a worker holds the maps.
    over: Mutex<Option<oneshot::Sender<bool>>>,
    /// Once the worker says goodbye: the announcements under way. Each
    /// ends once it is queued on its link, or will not be.
    farewells: Mutex<Option<Vec<oneshot::Receiver<()>>>>,
    /// Woken when membership declares a member dead or gone.
    pub(super) gone: Notify,
    /// The rounds of membership so far.
    pub(super) rounds: tokio::sync::watch::Sender<u64>,
    /// What the leave gave, once it is done: a worker leaves once, however
    /// many ask it to.
    left: tokio::sync::OnceCell<Handover>,
}

impl Leaving {
    /// From now on the worker takes no more writes.
    pub(crate) fn begin(&self) {
        self.begun.store(true, Ordering::SeqCst);
    }

    /// Whether the worker leaves, or has left.
    pub(crate) fn begun(&self) -> bool {
        self.begun.load(Ordering::SeqCst)
    }

    /// From now on [`farewell`](Self::farewell) keeps track.
    pub(crate) fn say_goodbye(&self) {
        *self.farewells.lock().expect("farewells lock") = Some(Vec::new());
    }

    /// What an announcement keeps, if the worker says goodbye, until it is
    /// queued on its link or will not be: dropping it ends the wait.
    pub(crate) fn farewell(&self) -> Option<oneshot::Sender<()>> {
        let mut farewells = self.farewells.lock().expect("farewells lock");
        let (done, waits) = oneshot::channel();
        farewells.as_mut()?.push(waits);
        Some(done)
    }

    /// Waits until every announcement is queued on its link, or will not
    /// be: its link opened, or failed to, or the member had left the view.
    pub(crate) async fn farewells(&self) {
        let waits = self.farewells.lock().expect("farewells lock").take();
        for wait in waits.into_iter().flatten() {
            let _ = wait.await;
        }
    }
}

/// Why a worker that leaves takes no write and no call. It is a refusal,
/// as nothing of it ran, and another worker may take it.
pub(crate) fn refusal() -> Failure {
    Failure::refused(
        "the worker stopped: it leaves its group or has left it, and takes no more writes and calls",
    )
}

impl Mesh {
    /// Leaves the group: hands over holds and maps, tells a few members,
    /// stops listening and closes every link. From the handover of the
    /// maps on, the worker takes no more writes. It leaves once: a second
    /// caller, such as the shutdown of a worker whose instance ended and
    /// that left then, waits for the first leave and gets what it gave.
    pub async fn leave(self: &Arc<Self>) -> Handover {
        *self.leaving.left.get_or_init(|| self.leave_once()).await
    }

    async fn leave_once(self: &Arc<Self>) -> Handover {
        // Assigned holds move to their next candidate, and other holds this
        // worker has are released, while the holds' rounds still run.
        for hold in self.holds.values() {
            hold.hand_off(self).await;
        }
        // From here on the worker takes no writes; its maps and its
        // register keys are handed over side by side.
        self.leaving.begin();
        // A start that a later one passed hands nothing over: its worker
        // stays.
        let registers = async {
            match self.is_passed() {
                true => BTreeMap::new(),
                false => self.state.hand_over_registers(self).await,
            }
        };
        let (mut handover, missed) = tokio::join!(hand_over(self), registers);
        if handover == Handover::Incomplete {
            self.fault(
                "the worker leaves, and no worker that stays is known to hold the entries of its maps"
                    .into(),
            );
        }
        if !missed.is_empty() {
            handover = Handover::Incomplete;
            let counts: Vec<String> = (missed.iter())
                .map(|(name, count)| format!("{count} of register [state.{name}]"))
                .collect();
            self.fault(format!(
                "the worker leaves, and these keys have no majority of their set without it: {}",
                counts.join(", ")
            ));
        }
        // A catch-up that waits for this worker lets it go on its goodbye,
        // so the goodbye says that it answered every catch-up question it
        // held, whole or saying it cannot. One it owes as it lost its state
        // and has not caught up ends the leave unfinished and with no
        // goodbye, as a crash ends a start, and the askers wait for it, as
        // for one that is down.
        let owed = self.owed_answers().await;
        if !owed.is_empty() {
            handover = Handover::Incomplete;
            self.fault(format!(
                "the worker leaves while the catch-ups of workers {owed:?} wait for its complete answer, and wait for it as for a worker that is down"
            ));
        }
        self.halt();
        // The group hears no goodbye from a start that a later one passed:
        // the worker did not leave.
        if !self.is_passed() && owed.is_empty() {
            self.leaving.say_goodbye();
            self.step_view_then(view::Input::Leave, || self.in_group.notify_waiters());
            // The announcements are on the links that close below.
            self.leaving.farewells().await;
            self.settle().await;
        }
        self.end().await;
        handover
    }

    /// Waits until each link has taken the frames queued on it, or closed,
    /// or membership declared its peer dead or gone: then it cuts the link,
    /// whose send may wait for a peer that takes nothing. A link with no
    /// member, such as a client's or one whose hello has not come, has no
    /// verdict to wait for, so the wait for it ends once its hello has
    /// ended, either way, and [`Mesh::end`] closes or cuts it with the
    /// others.
    /// Meanwhile
    /// membership, which left, watches the members whose links
    /// still hold frames for them, and only those: a peer that stopped, and
    /// takes no frame, ends the wait with its verdict. However slow a peer
    /// that answers is, it gets every frame. The worker still reads its
    /// links, so its probes are answered and a peer that leaves too is not
    /// held up.
    async fn settle(self: &Arc<Self>) {
        let links: Vec<_> = self
            .links
            .lock()
            .expect("links lock")
            .values()
            .cloned()
            .collect();
        let (ended, mut endings) = mpsc::unbounded_channel();
        let mut holding: BTreeMap<WorkerId, usize> = BTreeMap::new();
        for link in links {
            let member = link.is_member().then_some(link.worker);
            if let Some(id) = member {
                *holding.entry(id).or_default() += 1;
            }
            let (mesh, ended) = (self.clone(), ended.clone());
            self.driver.spawn(async move {
                tokio::select! {
                    () = link.written() => {}
                    () = link.gone() => {}
                    // Its send may wait for a peer that takes nothing.
                    () = mesh.verdict_on(member) => link.conn.abort(),
                    () = link.hello_ended(), if member.is_none() => {}
                }
                let _ = ended.send(member);
            });
        }
        drop(ended);
        self.step_view(view::Input::Watch(holding.keys().copied().collect()));
        while let Some(member) = endings.recv().await {
            let Some(id) = member else { continue };
            if let Some(count) = holding.get_mut(&id) {
                *count -= 1;
                if *count == 0 {
                    holding.remove(&id);
                    self.step_view(view::Input::Watch(holding.keys().copied().collect()));
                }
            }
        }
    }

    /// Whether membership declared member `id` dead or gone.
    fn has_verdict(&self, id: WorkerId) -> bool {
        let status = self.with_membership(|m| m.status(id)).flatten();
        status.is_some_and(|s| !s.in_view())
    }

    /// Ends once membership declares `member` dead or gone; never for a
    /// peer that is no member.
    async fn verdict_on(&self, member: Option<WorkerId>) {
        let Some(id) = member else {
            return std::future::pending().await;
        };
        loop {
            let woken = self.leaving.gone.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.has_verdict(id) {
                return;
            }
            woken.await;
        }
    }

    /// Stops every round and hold, without a word to the group. From here
    /// on the listeners end each new link at once; `end` releases them.
    pub(super) fn halt(&self) {
        self.driver.stop();
        self.state.end_catch_up();
        // Aborted with the lock released: an abort may drop what a task
        // holds at once, as the sim's executor does.
        let tasks = std::mem::take(&mut *self.tasks.lock().expect("tasks lock"));
        for task in tasks {
            task.abort();
        }
        for hold in self.holds.values() {
            hold.stop();
        }
        for blob in self.blobs.values() {
            blob.stop();
        }
    }

    /// Closes every link, and ends this start.
    pub(super) async fn end(self: &Arc<Self>) {
        // From here on this start takes no link: each is among these, or
        // refused.
        let links: Vec<_> = {
            let links = self.links.lock().expect("links lock");
            self.over.store(true, Ordering::Relaxed);
            self.oversized.close();
            links.values().cloned().collect()
        };
        // Each link closes once the peer has every frame queued on it, or
        // once it closed. A peer that has left too still reads (see
        // `Mesh::adopt`), so two that leave at once do not wait for each
        // other. No verdict comes any more, and a start that a later one
        // passed answers no probe: a link to a member declared dead or
        // gone is cut at once, and one that makes no progress for a whole
        // round of membership is cut then.
        let closing: Vec<_> = (links.iter().cloned())
            .map(|link| {
                let mesh = self.clone();
                self.driver.run(async move {
                    if link.is_member() && mesh.has_verdict(link.worker) {
                        link.conn.abort();
                        return;
                    }
                    link.close_or_cut(mesh.leaving.rounds.subscribe()).await;
                })
            })
            .collect();
        for link in closing {
            link.join().await;
        }
        for link in links {
            link.shut();
        }
        // A link whose reader has not ended by then is shut as well, and
        // this start keeps none of them.
        self.links.lock().expect("links lock").clear();
        self.pool.lock().expect("pool lock").clear();
        self.unlisten().await;
        // Nor does it write to its data directory, once the writes under
        // way are done, the mark of a start that was passed among them: a
        // later start loads what this one wrote last.
        let _marked = self.marking.lock().await;
        let mesh = self.clone();
        let _ = self.driver.block(move || mesh.state.close()).await;
    }

    /// Waits for `wait`, a step of a dial for `member`, unless membership
    /// declares the member dead or gone first. Then nobody may answer at
    /// `addr` any more, and the dial fails at once.
    pub(super) async fn unless_gone<T>(
        &self,
        addr: &str,
        member: Option<WorkerId>,
        wait: impl std::future::Future<Output = T>,
    ) -> Result<T, Unreached> {
        tokio::select! {
            biased;
            done = wait => Ok(done),
            () = self.verdict_on(member) => Err(Unreached {
                failure: Failure::new(
                    FailureKind::NotFound,
                    format!("{addr}: the worker there left its group, or died"),
                ),
                unreachable: false,
            }),
        }
    }

    /// Whether this worker has left, and takes no link and acts on no
    /// frame.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// Why a worker that has left opens no link.
    pub(super) fn may_dial(&self) -> Result<(), Failure> {
        if self.is_over() {
            return Err(refusal());
        }
        Ok(())
    }

    /// Whether this worker still takes writes and calls: until it leaves.
    pub(crate) fn takes_writes(&self) -> Result<(), Failure> {
        if self.leaving.begun() {
            return Err(refusal());
        }
        Ok(())
    }

    /// Feeds `input` to the `leave` state machine and carries out what it
    /// gives.
    pub(crate) fn step_leave(self: &Arc<Self>, input: machines::leave::Input) {
        self.step_core_then(machines::Input::Leave(input), || {});
    }
}

impl Link {
    /// Waits until the connection has taken every frame queued so far, or
    /// will take none.
    pub(crate) async fn written(&self) {
        let (done, taken) = oneshot::channel();
        let mark = Outgoing {
            bytes: Bytes::new(),
            written: Some(Box::new(move || {
                let _ = done.send(());
            })),
        };
        if self.out.send(mark).is_ok() {
            let _ = taken.await;
        }
    }

    /// Ends once this side has decided on the peer's hello, admitted or
    /// refused, or at once if it has.
    pub(super) async fn hello_ended(&self) {
        let mut greeted = self.greeted.subscribe();
        let _ = greeted.wait_for(Option::is_some).await;
    }

    /// Closes the link once the peer has every frame queued on it, or
    /// cuts it once a whole round of membership passes, counted on
    /// `rounds`, in which it wrote no frame. A live peer acknowledges what
    /// it was sent well within a round, whether its program reads or not;
    /// one that reads slowly still takes a frame in every round.
    pub(super) async fn close_or_cut(&self, rounds: tokio::sync::watch::Receiver<u64>) {
        tokio::select! {
            () = async {
                self.written().await;
                self.conn.close().await;
            } => {}
            () = self.stalls(rounds) => self.conn.abort(),
        }
    }

    /// Ends once a whole round passes in which this link wrote no frame.
    pub(super) async fn stalls(&self, mut rounds: tokio::sync::watch::Receiver<u64>) {
        // The round that begins next is the first whole one, however long
        // ago `rounds` was taken.
        rounds.mark_unchanged();
        let _ = rounds.changed().await;
        let mut seen = self.queues.written.load(Ordering::Relaxed);
        while rounds.changed().await.is_ok() {
            let now = self.queues.written.load(Ordering::Relaxed);
            if now == seen {
                return;
            }
            seen = now;
        }
    }
}

/// Stops taking writes, and returns once a worker that stays holds this
/// worker's maps, or once there is none.
pub(crate) async fn hand_over(mesh: &Arc<Mesh>) -> Handover {
    let maps: BTreeSet<String> = mesh.state.freeze(mesh);
    if maps.is_empty() {
        return Handover::Complete;
    }
    let (done, over) = oneshot::channel();
    *mesh.leaving.over.lock().expect("leave lock") = Some(done);
    let width = mesh.declared_replicas();
    let me = mesh.me().to_be_bytes();
    // The members are those of the view as of the step that starts the
    // leave: one that a join answer brings in before it is asked, and one
    // that comes after it joins the running leave. Each worker that leaves
    // asks the others in an order of its own.
    let order = |others| mesh.place_among(others, b"leave", &me, usize::MAX);
    mesh.step_core_with(|core, out| core.start_leave(maps, width, order, out), || {});
    match over.await {
        Ok(true) => Handover::Complete,
        _ => Handover::Incomplete,
    }
}

/// Carries out what the `leave` machine gave.
pub(crate) fn carry(mesh: &Arc<Mesh>, out: Vec<Output>) {
    for o in out {
        match o {
            Output::Ask {
                to,
                attempt,
                questions,
            } => {
                let m = mesh.clone();
                mesh.driver.spawn(async move {
                    let Ok(link) = m.member_link(to).await else {
                        m.step_leave(Input::Lost(attempt));
                        return;
                    };
                    let with_lacks = (questions.iter())
                        .map(|(&n, map)| (n, (map.clone(), Delta::default())))
                        .collect();
                    let asked = Attempt {
                        link: link.clone(),
                        questions: with_lacks,
                    };
                    (m.leaving.asked.lock().expect("leave lock")).insert(attempt, asked);
                    let sent = (questions.iter()).try_for_each(|(&n, map)| ask(&link, map, n));
                    if sent.is_err() || link.is_closed() {
                        lost(&m, link.id);
                    }
                });
            }
            Output::Tell { answered, next } => {
                let told = {
                    let mut asked = mesh.leaving.asked.lock().expect("leave lock");
                    asked.values_mut().find_map(|a| {
                        let (map, lacks) = a.questions.remove(&answered)?;
                        (a.questions).insert(next, (map.clone(), Delta::default()));
                        Some((a.link.clone(), map, lacks))
                    })
                };
                // Without its link, the attempt is lost already.
                if let Some((link, map, lacks)) = told
                    && (tell(&link, &map, &lacks, next).is_err() || link.is_closed())
                {
                    lost(mesh, link.id);
                }
            }
            Output::Over(holder) => {
                mesh.leaving.asked.lock().expect("leave lock").clear();
                if let Some(over) = mesh.leaving.over.lock().expect("leave lock").take() {
                    let _ = over.send(holder.is_some());
                }
            }
        }
    }
}

fn post(link: &Link, name: &str, message: StateMessage) -> Result<(), Failure> {
    link.post(&Frame::State(StateFrame {
        name: name.to_string(),
        message,
    }))
}

fn ask(link: &Link, map: &str, id: u64) -> Result<(), Failure> {
    post(link, map, StateMessage::MapHandOver { id })
}

/// Sends the entries of `lacks`, in pieces, and after them question `next`.
fn tell(link: &Link, map: &str, lacks: &Delta, next: u64) -> Result<(), Failure> {
    let mut piece: Vec<MapEntry> = Vec::new();
    let mut size = 0;
    for entry in to_entries(lacks) {
        let more = wire_size(&entry);
        if size + more > PIECE && !piece.is_empty() {
            post(
                link,
                map,
                StateMessage::MapDelta(std::mem::take(&mut piece)),
            )?;
            size = 0;
        }
        size += more;
        piece.push(entry);
    }
    post(link, map, StateMessage::MapDelta(piece))?;
    ask(link, map, next)
}

/// The worker at the other end of `link` answers question `id`: it stays,
/// and holds a copy of `map` with this digest.
pub(crate) fn held(mesh: &Arc<Mesh>, link: &Arc<Link>, map: &str, id: u64, digest: &Digest) {
    // A start that a later one passed keeps nothing for the group. It is
    // refused as at its hello; the link closes, and the worker is asked
    // again, over a link to its later start.
    if let Some(newest) = mesh.passed_by(link) {
        mesh.refuse_older(link, newest);
        return;
    }
    let equal = {
        let mut asked = mesh.leaving.asked.lock().expect("leave lock");
        let mut here = asked.values_mut().filter(|a| a.link.id == link.id);
        let Some((name, lacks)) = here.find_map(|a| a.questions.get_mut(&id)) else {
            return;
        };
        if name != map {
            return;
        }
        *lacks = mesh.state.lacks(map, digest);
        lacks.is_empty()
    };
    mesh.step_leave(Input::Answer {
        from: link.worker,
        question: id,
        equal,
    });
}

/// The worker at the other end of `link` answers question `id`: it leaves
/// too.
pub(crate) fn leaves(mesh: &Arc<Mesh>, link: &Link, id: u64) {
    mesh.step_leave(Input::Leaves {
        from: link.worker,
        question: id,
    });
}

/// The link with this id closed, or takes no more frames: what was asked
/// on it has no answer.
pub(crate) fn lost(mesh: &Arc<Mesh>, link: u64) {
    let lost: Vec<u64> = {
        let mut asked = mesh.leaving.asked.lock().expect("leave lock");
        let lost = asked.iter().filter(|(_, a)| a.link.id == link);
        let lost: Vec<u64> = lost.map(|(&n, _)| n).collect();
        for n in &lost {
            asked.remove(n);
        }
        lost
    };
    for attempt in lost {
        mesh.step_leave(Input::Lost(attempt));
    }
}

#[cfg(test)]
mod quic_tests;
#[cfg(test)]
mod tests;
