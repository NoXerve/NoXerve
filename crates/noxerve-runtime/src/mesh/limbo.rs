//! A worker in limbo (protocol.md, section 9.7): admitted, and without its
//! group's list yet, which only a worker in the group gives. It waits for
//! the start that admitted it to answer its gossip, admits nobody, and
//! tells those that ask it meanwhile that it is joining, with the join
//! machine its door ran. Once that start is gone, it joins again with that
//! machine, as the same start, through the same addresses, and goes on
//! telling them what it depends on. Meanwhile it watches that start
//! through its addresses, in turns on the membership rounds.

use super::*;
use crate::driver::Running;
use crate::joining::Answer;
use crate::machines::join::{self, Join, PAUSE_TICKS};
use crate::worker::JoinError;

#[cfg(test)]
mod tests;
mod turns;

use turns::Turns;

/// How a worker came to be in limbo.
pub(crate) struct Limbo {
    /// The join machine of its door, which admitted it.
    pub(crate) join: Join,
    /// How the door joined.
    pub(crate) config: Arc<joining::Config>,
    /// The address that admitted it, and the start there, if its hello
    /// named one.
    pub(crate) admitter: (String, Option<wire::Start>),
    /// Whether its data directory held no state of an earlier start.
    pub(crate) fresh: bool,
}

/// What a worker in limbo hears of.
pub(crate) enum Heard {
    /// A worker asks on this link to be admitted, with this request id;
    /// whether it holds stored membership of the group.
    Asked(Arc<Link>, u64, bool),
    /// That link closed.
    Gone(u64),
    /// The request numbered so, to this address, was answered.
    Answer(usize, u64, Answer),
    /// The pause before this address is asked again is over.
    Paused(usize),
    /// This start of a worker is known.
    Started(WorkerId, Incarnation),
    /// The watch through this address on this start ended so.
    Watched(usize, wire::Start, Answer),
}

impl Mesh {
    /// Puts this worker in limbo until it is in its group, or its start
    /// ends.
    pub(crate) fn enter_limbo(self: &Arc<Self>, limbo: Limbo) {
        let (tx, heard) = mpsc::unbounded_channel();
        *self.limbo.lock().expect("limbo lock") = Some(tx.clone());
        let mesh = self.clone();
        let task = self.driver.spawn(async move {
            let task = Task {
                join: limbo.join,
                config: limbo.config,
                admitter: limbo.admitter,
                fresh: limbo.fresh,
                heard: tx,
                askers: BTreeMap::new(),
                asks: BTreeMap::new(),
                pauses: BTreeMap::new(),
                admitted: BTreeMap::new(),
                refusals: BTreeMap::new(),
                turns: Turns::new([]),
                watches: BTreeMap::new(),
                next: 0,
                over: false,
            };
            task.run(&mesh, heard).await;
            *mesh.limbo.lock().expect("limbo lock") = None;
        });
        self.tasks.lock().expect("tasks lock").push(task);
    }

    /// Tells this worker's limbo what happened; whether it is in limbo.
    pub(super) fn hear_in_limbo(&self, heard: Heard) -> bool {
        let limbo = self.limbo.lock().expect("limbo lock");
        limbo.as_ref().is_some_and(|tx| tx.send(heard).is_ok())
    }
}

/// The task of a worker in limbo.
struct Task {
    join: Join,
    config: Arc<joining::Config>,
    admitter: (String, Option<wire::Start>),
    fresh: bool,
    heard: mpsc::UnboundedSender<Heard>,
    /// The links of the workers that asked, and their request ids.
    askers: BTreeMap<u64, (Arc<Link>, u64)>,
    /// The requests under way, by address, each with its number.
    asks: BTreeMap<usize, (u64, Running<()>)>,
    pauses: BTreeMap<usize, Running<()>>,
    /// The admissions this join has, by address, until one counts, with the
    /// start that admitted it.
    admitted: BTreeMap<usize, (Admitted, Option<wire::Start>)>,
    refusals: BTreeMap<usize, Refused>,
    /// The turns of the addresses the start that admitted this worker is
    /// watched through.
    turns: Turns,
    /// The watches on that start, by address.
    watches: BTreeMap<usize, Running<()>>,
    next: u64,
    /// The start cannot go on.
    over: bool,
}

impl Task {
    async fn run(mut self, mesh: &Arc<Mesh>, mut heard: mpsc::UnboundedReceiver<Heard>) {
        let mut rounds = mesh.leaving.rounds.subscribe();
        self.watch_anew(mesh);
        loop {
            let woken = mesh.in_group.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            let done = mesh.with_membership(|m| m.is_joined() || m.has_left());
            if self.over || done == Some(true) || mesh.is_over() || mesh.is_passed() {
                return;
            }
            tokio::select! {
                biased;
                () = woken => {}
                Some(heard) = heard.recv() => self.take(mesh, heard),
                () = self.config.founder.forced() => self.step(mesh, join::Input::Force),
                Ok(()) = rounds.changed() => self.round(mesh),
            }
        }
    }

    fn take(&mut self, mesh: &Arc<Mesh>, heard: Heard) {
        let input = match heard {
            Heard::Asked(link, id, holds) => {
                let at = link.id;
                let listen = link.listen();
                let holder = holds
                    .then(|| joining::holder(&mut self.config, link.worker, listen.as_deref()));
                self.askers.insert(at, (link, id));
                join::Input::Asked(at, holder)
            }
            Heard::Gone(link) => {
                self.askers.remove(&link);
                join::Input::Gone(link)
            }
            Heard::Answer(at, number, answer) => match self.answered(mesh, at, number, answer) {
                Some(input) => input,
                None => return,
            },
            Heard::Paused(at) => {
                self.pauses.remove(&at);
                join::Input::Paused(at)
            }
            // The start that admitted this worker is gone: a later start of
            // that worker is known. A link that closes, or an address that
            // does not answer for a while, says nothing of the kind: the
            // gossip join goes on asking it.
            Heard::Started(worker, incarnation) if self.is_passed(worker, incarnation) => {
                self.unwatch();
                join::Input::Again(None)
            }
            Heard::Started(..) => return,
            // A member said that the start that admitted this worker left
            // its view: it joins again, and keeps that start's address,
            // which then only an answer settles.
            Heard::Watched(at, start, answer) => {
                if self.admitter.1 != Some(start) || self.watches.remove(&at).is_none() {
                    return;
                }
                // Without a word, this address is asked again on a later
                // round.
                let Answer::Gone(later) = answer else {
                    self.turns.ended(at);
                    return;
                };
                // A later start is known: as on hearing of it. If an even
                // later one is known already, this worker heard of it, and
                // watches anew meanwhile.
                if let Some(later) = later
                    && mesh.hear(start.worker, later).is_err()
                {
                    return self.watch_anew(mesh);
                }
                self.unwatch();
                if later.is_some() {
                    return;
                }
                let kept = self.config.addrs.iter().position(|a| *a == self.admitter.0);
                join::Input::Again(kept)
            }
        };
        self.step(mesh, input);
    }

    /// Watches the start that admitted this worker through each address it
    /// joins through, that start's own among them, where a later start of
    /// that worker answers, in turns.
    fn watch_anew(&mut self, mesh: &Arc<Mesh>) {
        self.turns = Turns::new(0..self.config.addrs.len());
        self.watches.clear();
        self.watch(mesh);
    }

    /// Nothing is watched, and no address waits for its turn.
    fn unwatch(&mut self) {
        self.turns = Turns::new([]);
        self.watches.clear();
    }

    /// A membership round: the watches whose turn is over give way, and
    /// those whose turn came, or that ended without a word, are asked.
    fn round(&mut self, mesh: &Arc<Mesh>) {
        for at in self.turns.round() {
            self.watches.remove(&at);
        }
        self.watch(mesh);
    }

    /// While this worker waits for its admitter's list, asks the addresses
    /// whose turn it is to say once the start that admitted it leaves the
    /// view there.
    fn watch(&mut self, mesh: &Arc<Mesh>) {
        let Some(start) = self.admitter.1.filter(|_| self.join.has_ended()) else {
            return;
        };
        for at in self.turns.ask() {
            // While a link to the worker that admitted this one is open, its
            // address waits for a later round.
            if self.config.addrs[at] == self.admitter.0 && mesh.links_to(start.worker) {
                self.turns.ended(at);
                continue;
            }
            let (config, heard) = (self.config.clone(), self.heard.clone());
            let addr = self.config.addrs[at].clone();
            let watch = mesh.driver.run(async move {
                let answer = joining::watch(&config, &addr, start).await;
                let _ = heard.send(Heard::Watched(at, start, answer));
            });
            self.watches.insert(at, watch);
        }
    }

    /// Whether this start of a worker passes the one that admitted this
    /// worker.
    fn is_passed(&self, worker: WorkerId, incarnation: Incarnation) -> bool {
        self.admitter.1.is_some_and(|s| {
            s.worker == worker && crate::incarnation::passes(incarnation, s.incarnation)
        })
    }

    /// The input an answer to a request of this join gives, if it counts.
    fn answered(
        &mut self,
        mesh: &Arc<Mesh>,
        at: usize,
        number: u64,
        answer: Answer,
    ) -> Option<join::Input> {
        if self.asks.get(&at).is_none_or(|(asked, _)| *asked != number) {
            return None;
        }
        if !matches!(answer, Answer::Joining(..) | Answer::Late) {
            self.asks.remove(&at);
        }
        Some(match answer {
            Answer::Joining(from, reports) => join::Input::Joining { at, from, reports },
            // A group with another seed is not the one this worker was
            // admitted to: that address refuses, and the others go on.
            Answer::Admitted(admitted, _) if admitted.seed != mesh.seed => {
                let refused = Refused {
                    id: 0,
                    reason: RefusedReason::Unknown,
                    message: "its group's seed is not the one this worker was admitted with".into(),
                    incarnation: None,
                };
                self.refusals.insert(at, refused);
                join::Input::Refused { at, denied: false }
            }
            Answer::Admitted(admitted, by) => {
                self.admitted.insert(at, (admitted, by));
                join::Input::Admitted(at)
            }
            // A member knows a later start of this worker: this one is over,
            // as it would be at a hello.
            Answer::Refused(refused) => match refused.incarnation {
                Some(newest)
                    if refused.reason == RefusedReason::Superseded
                        && crate::incarnation::passes(newest, mesh.incarnation) =>
                {
                    mesh.superseded(newest);
                    self.over = true;
                    join::Input::Stopped
                }
                _ => {
                    let denied = refused.reason == RefusedReason::Denied;
                    self.refusals.insert(at, refused);
                    join::Input::Refused { at, denied }
                }
            },
            Answer::None(why) => join::Input::Unanswered(at, why),
            Answer::Late => join::Input::Late(at),
            Answer::Gone(_) => join::Input::Unanswered(at, "no answer to a join".into()),
        })
    }

    /// Feeds the join, and carries out what it gives.
    fn step(&mut self, mesh: &Arc<Mesh>, input: join::Input) {
        let mut out = Vec::new();
        self.join.step(input, &mut out);
        for o in out {
            match o {
                join::Output::Ask(at) => {
                    self.next += 1;
                    let (number, heard) = (self.next, self.heard.clone());
                    let config = self.config.clone();
                    let ask = mesh.driver.run(async move {
                        joining::ask(&config, &config.addrs[at], |answer| {
                            let _ = heard.send(Heard::Answer(at, number, answer));
                        })
                        .await;
                    });
                    self.asks.insert(at, (number, ask));
                }
                join::Output::Drop(at) => {
                    self.asks.remove(&at);
                }
                join::Output::Pause(at) => {
                    let (driver, heard) = (mesh.driver.clone(), self.heard.clone());
                    let pause = mesh.driver.run(async move {
                        driver.until(driver.after(PAUSE_TICKS)).await;
                        let _ = heard.send(Heard::Paused(at));
                    });
                    self.pauses.insert(at, pause);
                }
                join::Output::Answer(link, reports) => {
                    if let Some((link, id)) = self.askers.get(&link) {
                        let _ = link.post(&Frame::Joining(wire::Joining { id: *id, reports }));
                    }
                }
                join::Output::Joined(at) => {
                    let (admitted, by) = self.admitted.remove(&at).expect("the answer");
                    self.entered(mesh, at, admitted, by);
                }
                join::Output::Waits(on) => self.config.founder.tell(on, Some(&mesh.events)),
                // A start in limbo that holds stored membership of its
                // group resumes it as one set to found founds a group: with
                // the seed it was admitted with, which is that group's.
                join::Output::Found | join::Output::Resumed => {
                    self.stop();
                    mesh.record_group();
                    mesh.relist(None);
                    mesh.step_view_then(view::Input::Join(Vec::new()), || {
                        mesh.in_group.notify_waiters();
                    });
                }
                join::Output::Refused(at) => {
                    let refused = self.refusals.remove(&at).expect("the refusal");
                    let why = JoinError::Refused {
                        addr: self.config.addrs[at].clone(),
                        reason: refused.reason,
                        message: refused.message,
                    };
                    self.fail(mesh, why.to_string());
                }
                join::Output::Unreachable(tried) => {
                    let tried = tried
                        .into_iter()
                        .map(|(at, why)| (self.config.addrs[at].clone(), why))
                        .collect();
                    self.fail(mesh, JoinError::Unreachable { tried }.to_string());
                }
            }
        }
    }

    /// A worker of the group admitted this one again: it takes that
    /// answer as the one it joined with, and waits for that one's list. If
    /// the group knew it from before and it holds no state of an earlier
    /// start, it lost its state, and catches up.
    fn entered(
        &mut self,
        mesh: &Arc<Mesh>,
        at: usize,
        admitted: Admitted,
        by: Option<wire::Start>,
    ) {
        self.stop();
        let addr = self.config.addrs[at].clone();
        self.admitter = (addr.clone(), by);
        let known = admitted.earlier.is_some() || admitted.members.contains(&mesh.me);
        if self.fresh && known && !mesh.state.is_amnesic() {
            if let Err(e) = mesh.state.lost_state() {
                self.fail(mesh, format!("its lost state could not be recorded: {e}"));
                return;
            }
            crate::replicas::Replicas::catch_up(mesh, &admitted.members);
        }
        for hold in mesh.holds.values() {
            hold.relist(admitted.members.clone());
        }
        mesh.relist(Some(admitted.members));
        mesh.step_view(view::Input::Join(vec![addr]));
        self.watch_anew(mesh);
    }

    /// Nothing is asked any more.
    fn stop(&mut self) {
        self.asks.clear();
        self.pauses.clear();
        self.admitted.clear();
        self.unwatch();
    }

    /// Nobody admits this worker any more: its start ends, as one that
    /// could not join does.
    fn fail(&mut self, mesh: &Arc<Mesh>, why: String) {
        self.stop();
        self.over = true;
        let mesh = mesh.clone();
        mesh.clone().driver.spawn(async move {
            mesh.halt();
            mesh.end().await;
            mesh.events.emit(Event::JoinFailed { reason: why });
        });
    }
}

impl Mesh {
    /// Whether a link to `worker` is open.
    fn links_to(&self, worker: WorkerId) -> bool {
        self.pool.lock().expect("pool lock").open(worker).is_some()
    }

    /// The members the answer that admitted this worker named: its first
    /// view is complete once it holds those still alive.
    fn relist(&self, listed: Option<Vec<WorkerId>>) {
        if let Some(view) = self.core.lock().expect("core lock").view.as_mut() {
            view.relist(listed);
        }
    }
}
