//! How a worker of a group that grows is admitted, as the runtime's join
//! machine admits it (`machines::join`, docs/protocol.md, section 9.7). It
//! asks the addresses its operator gave it, in their order, and only a
//! worker in its group admits. One that is joining too, or in limbo,
//! answers that it is joining, with the report of what its own join
//! depends on. Once nobody can admit the worker or any start it depends on,
//! it fails or goes on asking, as it is set; only the founder starts a
//! group. A worker in limbo joins again, as the same start, through the
//! same addresses, once it learns that the start that admitted it is gone.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::super::{Bus, Event, Worker};
use super::Plant;
use crate::machines::join::{ATTEMPTS, PAUSE_TICKS};
use crate::machines::{Input, pins};

/// How a worker joins, as its operator set it up once: the addresses it is
/// given, which its later starts after a crash are given too, and its
/// setting for when nobody can admit it.
#[derive(Clone, Debug, Default)]
pub(in crate::machines::sim) struct Joining {
    /// Whether the operator set it up yet.
    drawn: bool,
    /// The workers whose addresses it is given, in the order it asks them.
    addresses: Vec<WorkerId>,
    /// The start the attempts below are of.
    start: u64,
    /// Per address, the attempts in a row that found its worker down: at
    /// [`ATTEMPTS`] the address is settled, and an answer opens it again.
    missed: BTreeMap<WorkerId, u32>,
    /// Set to `wait`, it goes on asking once nobody can admit it; set to
    /// `fail`, its join fails then, unless a start it depends on may still
    /// start a group.
    pub(in crate::machines::sim) waits: bool,
    /// Its join failed, as nobody could admit it: its program is told, and
    /// its start ends.
    pub(in crate::machines::sim) failed: bool,
    /// When it failed, no start its set reached ran in a group: each was
    /// down, or joining itself.
    pub(in crate::machines::sim) set_down: bool,
}

/// Whom a worker's join depends on, followed through the reports of those
/// that are joining too.
pub(in crate::machines::sim) struct Depends {
    /// Every start in it has a report that names whom it depends on: no
    /// admission can reach any of them.
    pub(in crate::machines::sim) closed: bool,
    /// One of them may start a group: the founder, the one worker set to
    /// found.
    pub(in crate::machines::sim) founds: bool,
    /// The workers that keep it open: those in limbo, whose report says
    /// that anybody may still admit them, and those down whose addresses
    /// are not settled yet.
    pub(in crate::machines::sim) open: BTreeSet<WorkerId>,
    /// The workers its addresses, and theirs, lead to that run in a group.
    pub(in crate::machines::sim) in_group: BTreeSet<WorkerId>,
}

/// What a worker's attempt to join came to.
enum Admission {
    /// A worker in its group admitted it.
    By(WorkerId),
    /// It starts the group.
    Founds,
    /// Nobody admitted it yet.
    Not,
}

impl Bus {
    /// Sets up how worker `id` joins, as its operator does once: the
    /// addresses of one to three of the workers up, in an order of the
    /// operator's, or worker 1's if none is up; the founder is given those
    /// of one to three of the others, which may not run yet. And whether it
    /// fails or waits when nobody can admit it.
    fn set_up(&mut self, id: WorkerId) {
        let mut from: Vec<WorkerId> = (self.workers.iter())
            .filter(|&(&w, x)| w != id && (id == 1 || x.up))
            .map(|(&w, _)| w)
            .collect();
        for i in (1..from.len()).rev() {
            let j = self.rng.below(i as u64 + 1) as usize;
            from.swap(i, j);
        }
        let given = match from.len() {
            0 => 0,
            n => 1 + self.rng.below(n.min(3) as u64) as usize,
        };
        from.truncate(given);
        if from.is_empty() && id != 1 {
            from.push(1);
        }
        if self.calling {
            from = if id == 1 { Vec::new() } else { vec![1] };
        }
        let waits = self.rng.below(2) == 0;
        let join = &mut self.workers.get_mut(&id).expect("a worker").join;
        (join.drawn, join.addresses, join.waits) = (true, from, waits);
    }

    /// Whether worker `x`'s membership is in its group.
    fn joined(x: &Worker) -> bool {
        let view = x.core.machine.view.as_ref();
        view.is_some_and(|v| v.membership().is_joined())
    }

    /// Whether worker `x` runs: it is up, and its join has not failed.
    fn runs(x: &Worker) -> bool {
        x.up && !x.join.failed
    }

    /// Whether worker `id` is in limbo: admitted, and without its group's
    /// list of workers yet.
    pub(in crate::machines::sim) fn in_limbo(&self, id: WorkerId) -> bool {
        let x = &self.workers[&id];
        x.up && x.admitted_by.is_some() && !Self::joined(x)
    }

    /// Whether worker `id` has not been admitted in its start: it runs, is
    /// in no group, and is not in limbo.
    pub(in crate::machines::sim) fn unadmitted(&self, id: WorkerId) -> bool {
        let x = &self.workers[&id];
        Self::runs(x) && x.admitted_by.is_none() && !Self::joined(x)
    }

    /// Worker `id` asks each of its addresses, in their order: the first
    /// whose worker runs and is in its group admits it. Each address whose
    /// worker does not run counts one more attempt without an answer.
    fn ask_addresses(&mut self, id: WorkerId) -> Option<WorkerId> {
        let calling = self.calling;
        let addresses = self.workers[&id].join.addresses.clone();
        for a in addresses {
            let (runs, joined) = (
                Self::runs(&self.workers[&a]),
                Self::joined(&self.workers[&a]),
            );
            let join = &mut self.workers.get_mut(&id).expect("a worker").join;
            let missed = join.missed.entry(a).or_default();
            *missed = match runs {
                true => 0,
                false => (*missed + 1).min(ATTEMPTS),
            };
            if runs && (calling || joined) {
                return Some(a);
            }
        }
        None
    }

    /// Whom worker `id`'s join depends on, as the reports passed on say:
    /// each address of it, and of each start it depends on, is settled, or
    /// leads to a worker that is joining, whose report it takes in.
    pub(in crate::machines::sim) fn depends(&self, id: WorkerId) -> Depends {
        let (mut seen, mut todo) = (BTreeSet::from([id]), vec![id]);
        let (mut founds, mut open, mut in_group) = (false, BTreeSet::new(), BTreeSet::new());
        while let Some(x) = todo.pop() {
            founds |= x == 1;
            let w = &self.workers[&x];
            for &a in &w.join.addresses {
                let y = &self.workers[&a];
                let settled = w.join.missed.get(&a).is_some_and(|&m| m >= ATTEMPTS);
                match (Self::runs(y), self.unadmitted(a)) {
                    (false, _) if settled => {}
                    (true, true) => {
                        if seen.insert(a) {
                            todo.push(a);
                        }
                    }
                    // Down and not settled yet, in limbo, or in its group,
                    // which admits the one that asks it next.
                    _ => {
                        open.insert(a);
                        if Self::runs(y) && Self::joined(y) {
                            in_group.insert(a);
                        }
                    }
                }
            }
        }
        Depends {
            closed: open.is_empty(),
            founds,
            open,
            in_group,
        }
    }

    /// What worker `id`'s attempt comes to now. The founder starts a group
    /// once nobody can admit it: at once the first time, as none of its
    /// addresses runs yet, and, started again, only if no worker in a group
    /// is reached through them, as its founding setting says.
    fn attempt(&mut self, id: WorkerId) -> Admission {
        if let Some(by) = self.ask_addresses(id) {
            return Admission::By(by);
        }
        if id != 1 || !self.depends(id).closed {
            return Admission::Not;
        }
        // Started again, it starts a second group while others are up in a
        // group of their own that it cannot see, until starting a group is
        // explicit and happens once.
        let again = self.workers[&id].incarnation > 1;
        if again && self.workers.iter().any(|(&x, w)| x != id && w.up) {
            let (now, w) = (self.now, self.workers.get_mut(&id).expect("a worker"));
            w.vote.refound(now, w.incarnation);
        }
        Admission::Founds
    }

    /// Starts worker `id`, or starts it again: as a worker that starts
    /// without state, it catches up on the pins of the workers it hears
    /// of, from those its admitter listed on; then it joins.
    pub(in crate::machines::sim) fn join(&mut self, id: WorkerId) {
        if !self.workers[&id].join.drawn {
            self.set_up(id);
        }
        let start = self.workers[&id].incarnation;
        let join = &mut self.workers.get_mut(&id).expect("a worker").join;
        if join.start != start {
            (join.start, join.failed, join.set_down) = (start, false, false);
            join.missed.clear();
        }
        // Its door lets it in once it is admitted, or founds.
        self.workers.get_mut(&id).expect("a worker").let_in = false;
        let admission = self.attempt(id);
        // Its data directory gives the start its universe and its mark of
        // not having caught up before any admission: a start that waits
        // for one grants as that mark says.
        let skip = self.plant == Plant::SkipCatchUp;
        let w = self.workers.get_mut(&id).expect("a worker");
        w.vote.begin(self.now);
        let (stored, catching_up) = (w.stored.clone(), w.catching_up && !skip);
        if let Some(p) = w.core.machine.pins.as_mut() {
            p.restore(stored, catching_up);
        }
        self.take(id, admission);
    }

    /// Worker `id`, in limbo, learned that the start that admitted it is
    /// gone: it joins again, as the same start, through the same addresses,
    /// counting their attempts anew, and takes the answer that admits it
    /// then.
    pub(in crate::machines::sim) fn join_again(&mut self, id: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        (w.admitted_by, w.rejoins) = (None, true);
        w.join.missed.clear();
        self.ask_again(id);
    }

    /// Worker `id`, joining again and not admitted yet, asks its addresses
    /// again after the pause, counting on from its attempts before.
    pub(in crate::machines::sim) fn ask_again(&mut self, id: WorkerId) {
        let admission = self.attempt(id);
        self.take(id, admission);
    }

    /// Takes what worker `id`'s attempt came to. Not admitted, it asks
    /// again after the runtime's pause, as the runtime's join asks every
    /// address again that did not admit it, unless nobody can admit it nor any start it
    /// depends on, none of them may start a group, and it is set to fail:
    /// then its join fails, and its start ends.
    fn take(&mut self, id: WorkerId, admission: Admission) {
        let by = match admission {
            Admission::By(by) => Some(by),
            Admission::Founds => None,
            Admission::Not => {
                let depends = self.depends(id);
                let w = self.workers.get_mut(&id).expect("a worker");
                let start = w.incarnation;
                // Not admitted, it is in no group: its first view is not
                // complete.
                let first = w.join.addresses.first().copied();
                w.by = first;
                w.core.machine.view = Some(super::super::view_machine(
                    id,
                    start,
                    Some(first.into_iter().collect()),
                ));
                if depends.closed && !depends.founds && !w.join.waits {
                    w.join.set_down = depends.in_group.is_empty();
                    self.fail(id);
                } else {
                    // The runtime's join pauses so before it asks again
                    // (`joining.rs`, `mesh/limbo.rs`): this mirrors that
                    // pause, and changes with it.
                    self.at(PAUSE_TICKS, Event::Admit { id, start });
                }
                return;
            }
        };
        self.admit(id, by);
    }

    /// Worker `id`'s join failed: its start ends, and its links close.
    fn fail(&mut self, id: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        (w.join.failed, w.up) = (true, false);
        let others: Vec<WorkerId> = self.workers.keys().copied().collect();
        self.lives.ended(id, others.iter().copied());
        for at in others.into_iter().filter(|&w| w != id) {
            let delay = 1 + self.rng.below(30);
            self.at(delay, Event::Gone { at, gone: id });
        }
    }

    /// Worker `id` is admitted by `by`, or starts the group if `by` is none.
    fn admit(&mut self, id: WorkerId, by: Option<WorkerId>) {
        let members = by.map(|by| self.workers[&by].pins().view());
        let w = self.workers.get_mut(&id).expect("a worker");
        w.by = by;
        (w.admitted_by, w.rejoins) = (by, false);
        // As a worker's start does: its first view is complete only once it
        // knows of every member its admission listed. One that starts the
        // group lists none, whatever it asked before.
        if let Some(members) = members.clone().filter(|_| !self.calling) {
            w.core.machine.view =
                Some(super::super::view_machine(id, w.incarnation, Some(members)));
        } else if by.is_none() {
            w.core.machine.view = Some(super::super::view_machine(id, w.incarnation, None));
        }
        if let Some(members) = members.clone() {
            self.input(id, Input::Pins(pins::Input::Seen(members)));
        }
        let catching_up = self.workers[&id].catching_up && self.plant != Plant::SkipCatchUp;
        if catching_up {
            // Stored before the first question: whom this admission lists,
            // with whom earlier starts were listed and asked.
            let w = self.workers.get_mut(&id).expect("a worker");
            if self.plant == Plant::ForgetAsking {
                w.catch_up_list.clear();
            }
            let listed = members.clone().unwrap_or_default();
            let asked = w.catch_up_list.iter().copied();
            let members = pins::Pins::catch_up_asks(id, &listed, asked);
            w.catch_up_list = members.iter().copied().collect();
            self.input(
                id,
                Input::Pins(pins::Input::CatchUp {
                    declares: true,
                    members,
                    lost: false,
                }),
            );
        }
        // Its questions and its membership join are sent by two tasks, over
        // links that open each at a time of its own: a member may be asked
        // long before it has the asker in view.
        let after = match self.calling {
            true => 0,
            false => self.rng.below(200),
        };
        let start = self.workers[&id].incarnation;
        self.at(after, Event::EnterGroup { id, by, start });
        // Its door lets it in, and what waited there comes now.
        self.let_in(id);
    }
}

/// A start that nobody admits takes no frame in before its door lets it
/// in. The members' probes of its earlier start wait at its door, nothing
/// answers them, and the members find that start gone. Planted, the door
/// lets every frame in, the new start answers for the earlier one, and the
/// members keep it in their views. So, in seed 208163100, a member kept a
/// gone start alive, and its gossip took the new start into its group with
/// no admission, where it never caught up.
#[test]
fn a_start_nobody_admitted_takes_no_gossip_in() {
    let mut bus = Bus::growth(1, 3, 30_000, false, Plant::None);
    bus.run(20_000);
    let joined = |bus: &Bus, id| Bus::joined(&bus.workers[&id]);
    assert!((1..=3).all(|id| joined(&bus, id)), "a group of three");
    // Worker 3 starts again, given no address that could admit it, and
    // goes on asking.
    let w = bus.workers.get_mut(&3).expect("a worker");
    (w.join.addresses, w.join.waits) = (Vec::new(), true);
    bus.handle(Event::Crash(3));
    bus.run(bus.now + 5_000);
    assert!(bus.workers[&3].up, "started again");
    assert!(bus.unadmitted(3), "in no group");
    let views = bus.views();
    assert!(
        [1, 2].iter().all(|m| !views[m].contains(&3)),
        "the members find its earlier start gone: {views:?}"
    );
    assert!(
        !bus.workers[&3].held.is_empty(),
        "their probes came to its door"
    );
}
