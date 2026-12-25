//! The decree model as Stateright searches it: first states, actions and
//! properties.

use stateright::{Model, Property};

use super::*;

impl DecreeModel {
    /// Every client whose epoch is certified starts its first use.
    fn start_clients(&self, w: &mut World) {
        for (i, &e) in self.clients.iter().enumerate() {
            if w.clients[i] == Client::Waiting && e <= w.certified {
                w.clients[i] = Client::Running(e, Vec::new());
                for m in members(self.place(e as usize)) {
                    Self::send(w, 10 + i as u8, m, Msg::First(i as u8, e));
                }
            }
        }
    }

    /// Whether member `m` counts out of a completion: dead (see the
    /// reductions), without its state, or dropped and not come back.
    fn counts_out(&self, w: &World, m: u8) -> bool {
        self.unreachable(w, m)
    }

    /// The lifetimes of the region's first sets that the change to `c`
    /// reads, by the definition.
    fn region_lifetimes(&self, w: &World, c: u8) -> Set {
        let bits = self.settled_by_definition(w, c - 1);
        Self::region(bits, c).fold(0, |a, j| a | self.place(j as usize))
    }

    /// Whether the latest change certified may complete. Every lifetime of
    /// the stem set before reported or counts out. A lifetime of the
    /// region outside it is waited for only while it is up and a first set
    /// of the region that holds it has fewer than a read quorum of reports.
    fn ready(&self, w: &World) -> bool {
        let c = w.complete + 1;
        if c > w.certified {
            return false;
        }
        let t = self.stems[c as usize - 1];
        let reported = members(self.all())
            .filter(|&m| w.members[m as usize].done >= c)
            .fold(0, |a, m| a | bit(m));
        let stem = members(t).all(|m| reported & bit(m) != 0 || self.counts_out(w, m));
        let bits = self.settled_by_definition(w, c - 1);
        let short = |m: u8| {
            Self::region(bits, c).any(|j| {
                let s = self.place(j as usize);
                s & bit(m) != 0 && (s & reported).count_ones() < read_quorum(s)
            })
        };
        let waited = |m: u8| {
            let n = &w.members[m as usize];
            if self.mutant == DecreeMutant::WaitsForTheDead {
                !n.lost
            } else {
                n.up() && short(m)
            }
        };
        let others = self.region_lifetimes(w, c) & !t;
        stem && members(others).all(|m| reported & bit(m) != 0 || !waited(m))
    }

    /// Whether the next change may be certified: the lifetimes it drops
    /// are over. A null change also needs no change open, a region that
    /// is not empty, and a comeback since the latest decree of a lifetime
    /// of it that the decree lacks.
    fn certifiable(&self, w: &World) -> bool {
        let c = w.certified as usize + 1;
        if c >= self.stems.len() {
            return false;
        }
        let over = |m: u8| {
            let n = &w.members[m as usize];
            !n.alive || n.lost || n.declared
        };
        if !members(self.stems[c - 1] & !self.stems[c]).all(over) {
            return false;
        }
        if self.stems[c] != self.stems[c - 1] {
            return true;
        }
        if w.complete != w.certified {
            return false;
        }
        let bits = self.settled_by_definition(w, w.complete);
        if bits & bit(w.complete) != 0 {
            return false;
        }
        self.mutant == DecreeMutant::NullWithoutComeback || self.came_back(w, c as u8)
    }

    /// Whether a lifetime of the region of the change to `c`, that the
    /// latest decree lacks, came back since that decree and is up: the
    /// ground of a null change (rule 11).
    fn came_back(&self, w: &World, c: u8) -> bool {
        let back = members(w.back & !w.reported[w.complete as usize])
            .filter(|&m| w.members[m as usize].up())
            .fold(0, |a, m| a | bit(m));
        back & self.region_lifetimes(w, c) != 0
    }

    /// Whether worker `m` may come back: it was declared dead, has not
    /// come back yet, and a certified change dropped it.
    fn may_return(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        n.alive && !n.lost && n.declared && !n.later && self.dropped(w, m)
    }

    /// Handles `e`; the sender of a round message hears the answer if
    /// `heard`.
    fn deliver(&self, w: &mut World, e: Envelope, heard: bool) {
        let (from, to) = (e.from, e.to);
        if !w.members[to as usize].alive {
            return;
        }
        match e.msg {
            Msg::Resolve(j, b) => return self.resolve(w, from, to, j, b, heard),
            Msg::Settle(b, v) => return self.settle(w, from, to, b, v, heard),
            _ => {}
        }
        if w.members[to as usize].lost {
            return;
        }
        match e.msg {
            Msg::First(i, epoch) => self.handle_first(w, to, i, epoch),
            Msg::Push(c, reply) => {
                Self::take_push(w, from, to, c, reply);
                self.settle_held(w, to);
            }
            Msg::Know(v) => {
                Self::know(w, to, v);
                self.settle_held(w, to);
            }
            Msg::Resolve(..) | Msg::Settle(..) => {}
        }
    }
}

const SAFE: &str = "every vote is for a value safe at its ballot";
const ONE_VALUE: &str = "one value is voted in each ballot";
const VFIND: &str = "every first ballot's value is VFindSafe on the decree's read sets";
const SETTLED: &str = "every worker computes settled as the definition gives it";
const ONE_SET: &str = "a key has at most one first set";
const COMPLETES: &str = "every certified change completes";
const NULLS: &str = "every null change follows a comeback since the decree before";
const USABLE: &str = "every client ends";

/// The names of the properties that always hold, for the tests.
pub const ALWAYS: [&str; 8] = [
    SAFE, ONE_VALUE, VFIND, SETTLED, ONE_SET, COMPLETES, NULLS, USABLE,
];

impl Model for DecreeModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut members: [Member; 8] = Default::default();
        for (m, n) in members.iter_mut().enumerate() {
            n.alive = self.all() & (1 << m) != 0;
            n.settled = bit(0);
        }
        let mut w = World {
            members,
            clients: vec![Client::Waiting; self.clients.len()],
            net: Vec::new(),
            certified: 0,
            complete: 0,
            reported: [0; EPOCHS],
            unreached: [0; EPOCHS],
            snaps: Default::default(),
            open: Vec::new(),
            rounds: 0,
            bids: 0,
            faults: self.faults,
            deaf: false,
            cast: Vec::new(),
            learned: Vec::new(),
            used: false,
            back: 0,
            flaps: self.flaps,
            broken: 0,
        };
        self.start_clients(&mut w);
        self.canonical(&mut w);
        vec![w]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        // Faults first: the search takes the last action first, so runs
        // without faults are searched before those with them.
        for (_, e) in &w.net {
            if w.faults > 0 && matches!(e.msg, Msg::Resolve(..) | Msg::Settle(..)) {
                if self.kinds != Faults::Twice {
                    actions.push(Action::Mute(*e));
                }
                if self.kinds != Faults::Lost {
                    actions.push(Action::Twice(*e));
                }
            }
        }
        for m in members(self.all()) {
            let n = &w.members[m as usize];
            if !n.alive {
                continue;
            }
            if self.mortal & bit(m) != 0 {
                actions.push(Action::Die(m));
            }
            if self.amnesiac & bit(m) != 0 && !n.lost {
                actions.push(Action::Forget(m));
            }
            let flap = n.later && w.flaps > 0;
            if self.returning & bit(m) != 0 && !n.lost && (!n.declared || flap) {
                actions.push(Action::Declare(m));
            }
            if self.may_return(w, m) {
                actions.push(Action::Return(m));
            }
        }
        if self.certifiable(w) {
            actions.push(Action::Certify);
        }
        if self.ready(w) {
            actions.push(Action::Complete);
        }
        for m in members(self.all()) {
            let n = &w.members[m as usize];
            if !n.acts() {
                continue;
            }
            if n.epoch < w.certified {
                actions.push(Action::Learn(m));
            }
            if n.heard < w.complete {
                actions.push(Action::Hear(m));
            }
            if self.reportable(w, m).is_some() {
                actions.push(Action::Report(m));
            }
            if self.may_resolve(w, m) {
                actions.push(Action::Resolve(m));
            }
        }
        let mut dead: Set = 0;
        for (_, e) in &w.net {
            actions.push(Action::Deliver(*e));
            if e.from < 10 && !w.members[e.from as usize].alive {
                dead |= bit(e.from);
            }
        }
        actions.extend(members(dead).map(Action::Drop));
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Certify => {
                let c = w.certified as usize + 1;
                if self.stems[c] == self.stems[c - 1] && !self.came_back(&w, c as u8) {
                    w.broken |= GROUNDLESS;
                }
                w.certified = c as u8;
                self.start_clients(&mut w);
                for m in members(self.stems[c - 1] & !self.stems[c]) {
                    if self.unreachable(&w, m) {
                        Self::give_up_pushes(&mut w, m);
                    }
                }
                self.settle_all(&mut w);
            }
            Action::Complete => {
                let c = w.complete + 1;
                let reported = members(self.all())
                    .filter(|&m| w.members[m as usize].done >= c)
                    .fold(0, |a, m| a | bit(m));
                let unreached =
                    members(reported).fold(0, |a, m| a | w.members[m as usize].skipped[c as usize]);
                w.complete = c;
                w.reported[c as usize] = reported;
                w.unreached[c as usize] = unreached;
                w.back = 0;
                self.settle_all(&mut w);
            }
            Action::Learn(m) => {
                let to = w.members[m as usize].epoch + 1;
                self.learn(&mut w, m, to);
                let complete = w.complete;
                self.hear_to(&mut w, m, complete);
                self.settle_held(&mut w, m);
            }
            Action::Hear(m) => {
                self.hear(&mut w, m);
                self.settle_held(&mut w, m);
            }
            Action::Report(m) => {
                let c = self.reportable(&w, m)?;
                w.members[m as usize].done = c;
            }
            Action::Die(m) => {
                let n = &mut w.members[m as usize];
                n.alive = false;
                n.held.clear();
                w.net.retain(|(_, e)| e.to != m);
                Self::end_rounds(&mut w, m);
                Self::give_up_pushes(&mut w, m);
                self.settle_all(&mut w);
            }
            Action::Forget(m) => {
                let n = &mut w.members[m as usize];
                *n = Member {
                    alive: true,
                    lost: true,
                    epoch: n.epoch,
                    heard: n.heard,
                    carried: n.carried,
                    done: n.done,
                    skipped: n.skipped,
                    settled: n.settled,
                    ..Member::default()
                };
                Self::end_rounds(&mut w, m);
                Self::give_up_pushes(&mut w, m);
                self.settle_all(&mut w);
            }
            Action::Declare(m) => {
                let n = &mut w.members[m as usize];
                if n.later {
                    n.later = false;
                    w.flaps -= 1;
                }
                n.declared = true;
                if self.unreachable(&w, m) {
                    Self::give_up_pushes(&mut w, m);
                }
                self.settle_all(&mut w);
            }
            Action::Return(m) => {
                w.members[m as usize].later = true;
                w.back |= bit(m);
                self.settle_all(&mut w);
            }
            Action::Resolve(m) => {
                let k = w.members[m as usize].epoch;
                Self::start_round(&mut w, m, self.place(k as usize));
            }
            Action::Deliver(e) => {
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, true);
            }
            Action::Drop(m) => w.net.retain(|(_, x)| x.from != m),
            Action::Mute(e) => {
                w.faults -= 1;
                w.deaf = true;
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, false);
            }
            Action::Twice(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, true);
            }
        }
        self.canonical(&mut w);
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        fn idle(m: &DecreeModel, w: &World) -> bool {
            let mut next = Vec::new();
            m.actions(w, &mut next);
            next.iter().all(Action::is_fault)
        }
        vec![
            Property::always(SAFE, |_, w: &World| w.broken & UNSAFE == 0),
            Property::always(ONE_VALUE, |_, w: &World| {
                DecreeModel::one_value_per_ballot(w)
            }),
            Property::always(VFIND, |_, w: &World| w.broken & UNLIKE == 0),
            Property::always(SETTLED, |m: &DecreeModel, w: &World| {
                m.settled_as_defined(w)
            }),
            Property::always(ONE_SET, |m: &DecreeModel, w: &World| {
                m.first_sets(w).len() <= 1
            }),
            Property::always(COMPLETES, |m: &DecreeModel, w: &World| {
                w.complete == w.certified || !idle(m, w)
            }),
            Property::always(NULLS, |_, w: &World| w.broken & GROUNDLESS == 0),
            Property::always(USABLE, |m: &DecreeModel, w: &World| {
                !m.live
                    || w.deaf
                    || m.lost_a_quorum(w)
                    || w.clients.iter().all(|c| !matches!(c, Client::Running(..)))
                    || m.out_of_rounds(w)
                    || !idle(m, w)
            }),
            Property::sometimes("a first use completes", |_, w: &World| w.used),
            Property::sometimes("two rounds are open at once", |_, w: &World| {
                w.open.len() >= 2
            }),
        ]
    }
}
