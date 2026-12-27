//! How a worker of a group that grows is admitted: through a worker in
//! its group, and again, as the same start, once it learns in limbo that
//! the start that admitted it is gone.

use noxerve_placement::WorkerId;

use super::super::{Bus, Event, Worker};
use super::Plant;
use crate::machines::{Input, pins};

impl Bus {
    /// The worker that `id` asks to admit it: any that is up and in its
    /// group, or else any that is up, or worker 1. Only one in its group
    /// admits: a worker in limbo, or joining, answers that it joins too.
    pub(in crate::machines::sim) fn admitter(&mut self, id: WorkerId) -> WorkerId {
        let up = |joined: bool| -> Vec<WorkerId> {
            let in_group = |x: &Worker| !joined || Self::joined(x);
            (self.workers.iter())
                .filter(|&(&w, x)| !self.calling && w != id && x.up && in_group(x))
                .map(|(&w, _)| w)
                .collect()
        };
        let (members, up) = (up(true), up(false));
        let from = if members.is_empty() { up } else { members };
        match from.len() {
            0 => 1,
            n => from[self.rng.below(n as u64) as usize],
        }
    }

    /// Whether worker `x`'s membership is in its group.
    fn joined(x: &Worker) -> bool {
        let view = x.core.machine.view.as_ref();
        view.is_some_and(|v| v.membership().is_joined())
    }

    /// Whether worker `id` is in limbo: admitted, and without its group's
    /// list of workers yet.
    pub(in crate::machines::sim) fn in_limbo(&self, id: WorkerId) -> bool {
        let x = &self.workers[&id];
        x.up && x.admitted_by.is_some() && !Self::joined(x)
    }

    /// The worker that `id` joins through, and whether the founder, started
    /// again, starts the group again.
    fn joins_through(&mut self, id: WorkerId) -> Option<WorkerId> {
        // The founder starts a group the first time; started again, it
        // joins through a worker in the group, as an operator starts it with
        // the address of one that runs. If no other is in a group, it starts
        // the group again, as its founding rule says, and the others join it.
        let by = match id {
            1 => self.member_up(id),
            _ => Some(self.admitter(id)),
        };
        // Started again, it starts a second group while others are up in a
        // group of their own that it cannot see, until starting a group is
        // explicit and happens once.
        let again = self.workers[&id].incarnation > 1;
        if id == 1 && by.is_none() && again && self.workers.iter().any(|(&x, w)| x != id && w.up) {
            let (now, w) = (self.now, self.workers.get_mut(&id).expect("a worker"));
            w.vote.refound(now, w.incarnation);
        }
        by
    }

    /// Starts worker `id`, or starts it again: as a worker that starts
    /// without state, it catches up on the pins of the workers it hears
    /// of, from those its admitter listed on; then it joins.
    pub(in crate::machines::sim) fn join(&mut self, id: WorkerId) {
        let by = self.joins_through(id);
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
        self.admit(id, by);
    }

    /// Worker `id`, in limbo, learned that the start that admitted it is
    /// gone: it joins again, as the same start, and takes the answer that
    /// admits it then. The founder starts the group again if no other is
    /// in one, as its founding rule says.
    pub(in crate::machines::sim) fn join_again(&mut self, id: WorkerId) {
        let by = self.joins_through(id);
        let w = self.workers.get_mut(&id).expect("a worker");
        (w.admitted_by, w.rejoins) = (None, true);
        if by.is_none() {
            w.core.machine.view = Some(super::super::view_machine(id, w.incarnation, None));
        }
        self.admit(id, by);
    }

    /// Worker `id` asks `by` to admit it, or starts the group if `by` is
    /// none.
    fn admit(&mut self, id: WorkerId, by: Option<WorkerId>) {
        // Only a worker that runs and is in its group admits: while the one
        // it joins through is down, or not in a group, it asks again, as a
        // worker's join does.
        let calling = self.calling;
        let refuses = |x: &Worker| !x.up || (!calling && !Self::joined(x));
        if let Some(b) = by.filter(|b| refuses(&self.workers[b])) {
            let w = self.workers.get_mut(&id).expect("a worker");
            w.by = Some(b);
            let start = w.incarnation;
            // Not admitted, it is in no group: its first view is not
            // complete.
            w.core.machine.view = Some(super::super::view_machine(id, start, Some(vec![b])));
            self.at(50, Event::Admit { id, start });
            return;
        }
        let members = by.map(|by| self.workers[&by].pins().view());
        let w = self.workers.get_mut(&id).expect("a worker");
        w.by = by;
        (w.admitted_by, w.rejoins) = (by, false);
        // As a worker's start does: its first view is complete only once it
        // knows of every member its admission listed.
        if let Some(members) = members.clone().filter(|_| !self.calling) {
            w.core.machine.view =
                Some(super::super::view_machine(id, w.incarnation, Some(members)));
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
    }

    /// A worker other than `id` that is up and in a group, if any.
    fn member_up(&self, id: WorkerId) -> Option<WorkerId> {
        let mut up = self.workers.iter().filter(|(w, x)| **w != id && x.up);
        up.find(|(_, x)| Self::joined(x) && !self.calling)
            .map(|(w, _)| *w)
    }
}
