//! A Stateright model of the stem set: a change of it, agreed by its
//! keepers, and first uses of one key across that change
//! (docs/protocol.md, section 9.5, "Stem set").
//!
//! The stem set is designed and not built yet, so this model states the
//! protocol's rules itself, where the other models drive the real state
//! machines. Once the runtime has the stem's state machines, the model is
//! to drive those instead, and its planted bugs move into them.
//!
//! # What is modelled
//!
//! - **The stem.** Workers 1, 2 and 3 are the stem set at epoch 1, and its
//!   keepers. Worker 4 joined since. Proposer 1 proposes the set with
//!   worker 4 taken in; proposer 2 the set with worker 4 taken in and
//!   worker 3 dropped, as a keeper does whose view holds worker 3 no more.
//!   Each runs single-decree Paxos for epoch 2 on the keepers, with at most
//!   [`StemModel::bids`] ballots. A certificate is a write quorum of
//!   acceptances.
//! - **The carry.** The certifying proposer tells every worker of either
//!   set. A worker of the set at epoch 1 that learns of epoch 2, from that
//!   message or from a request that names it, first stops accepting first
//!   uses at epoch 1; then it pushes its pin to the members of the key's
//!   set at 2 that the set at 1 did not hold, and once each took it,
//!   reports that it is done. Once all three are done, the change is
//!   complete, and the proposer tells the workers of the new set.
//! - **The key.** One key with three replicas, ranked 4, 3, 1, 2: its first
//!   set is {1, 2, 3} at epoch 1, and {1, 3, 4} or {1, 2, 4} at epoch 2.
//!   Client 10 uses it first at epoch 1; client 20 at epoch 2, once a
//!   certificate exists. A member that is pinned answers with its pin. A
//!   member newly placed at 2, worker 4, takes a first use only once the
//!   key is resolved there: a pin was pushed to it, the change is
//!   complete, or a read quorum of the set at 1 answered its question,
//!   each of them stopping first uses at 1 before it answers.
//! - **Network.** The messages in flight are a set: any can be handled
//!   next. A request's answer reaches its sender in the same step; a
//!   request can be lost, or handled with a copy left in flight.
//! - **Faults.** Losses and duplicates count against
//!   [`StemModel::faults`]; [`StemModel::amnesia`] keepers may lose their
//!   keeper state. A keeper that lost it answers no `prepare` or `accept`
//!   again (rule 9). Only the keeper state is lost: a worker that loses its
//!   pins as well is the register's recovery's to cover.
//!
//! # Properties
//!
//! - always: every certificate of epoch 2 names one set;
//! - always: every first use that completes takes one set;
//! - sometimes: a first use completes at epoch 1, and one at epoch 2; a
//!   change completes; a pin is pushed; worker 4 resolves the key by
//!   asking (the model is not vacuous).

use std::hash::{DefaultHasher, Hash, Hasher};

use stateright::{Model, Property};

/// A set of the workers 1 to 4, one bit each.
pub type Set = u8;

const fn bit(w: u8) -> Set {
    1 << w
}

fn members(s: Set) -> impl Iterator<Item = u8> {
    (1u8..=4).filter(move |&w| s & bit(w) != 0)
}

/// The stem set at epoch 1, which is also its keepers.
pub const T1: Set = bit(1) | bit(2) | bit(3);

/// What proposers 1 and 2 propose for epoch 2.
pub const PROPOSALS: [Set; 2] = [T1 | bit(4), bit(1) | bit(2) | bit(4)];

/// The key's ranking of the workers, first to last.
const RANK: [u8; 4] = [4, 3, 1, 2];

/// The key's declared replicas.
const REPLICAS: usize = 3;

/// The clients: the one that uses the key first at epoch 1, and the one at
/// epoch 2.
const CLIENTS: [u8; 2] = [10, 20];

/// The key's first set over the stem set `t`.
pub fn place(t: Set) -> Set {
    RANK.iter()
        .filter(|&&w| t & bit(w) != 0)
        .take(REPLICAS)
        .fold(0, |s, &w| s | bit(w))
}

fn majority(s: Set) -> u32 {
    s.count_ones() / 2 + 1
}

/// A bug planted in the model, to show that the model finds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StemMutant {
    /// No planted bug.
    #[default]
    None,
    /// A worker takes a first use at epoch 1 after it learned of epoch 2.
    FirstUseAfterFreeze,
    /// A proposer certifies a change on one keeper's promise and
    /// acceptance.
    NonQuorumChange,
    /// A keeper that lost its state answers `prepare` and `accept` from
    /// nothing.
    AmnesiacKeeperVotes,
    /// A worker reports its carry done without pushing its pin.
    CarrySkipsPin,
}

/// A ballot: a round, then the proposer.
pub type Ballot = (u8, u8);

/// A message in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// To a keeper: phase 1 of the round for epoch 2.
    Prepare(Ballot),
    /// To a keeper: phase 2, with the change.
    Accept(Ballot, Set),
    /// To a worker: epoch 2 is certified with this set.
    Changed(Set),
    /// To a worker newly placed: the key's pin.
    Push(Set),
    /// To a proposer: the sender's carry to this set is done.
    Done(Set),
    /// To a worker: the change is complete.
    Carried,
    /// To a member of the key's set: a first use at this epoch, with the
    /// stem set of that epoch.
    First(u8, Set),
    /// To a member of the key's set at epoch 1: whether the key is pinned,
    /// with the stem set of epoch 2.
    Resolve(Set),
    /// To a client: the answer to a first use that was held.
    Answer(Answer),
}

/// A member's answer to a first use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// It took it.
    Accepted,
    /// It is pinned to this set.
    Pinned(Set),
    /// It knows a later epoch.
    Newer,
}

/// A message with its sender and receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sender.
    pub from: u8,
    /// The receiver.
    pub to: u8,
    /// The message.
    pub msg: Msg,
}

fn key(e: &Envelope) -> u64 {
    let mut h = DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Member {
    /// The epoch it knows: 1, or 2 once it learned of the change.
    stem: u8,
    /// The stem set at epoch 2, once known.
    t2: Set,
    pin: Option<Set>,
    /// The workers whose `taken` its pushes wait for.
    pushing: Set,
    done: bool,
    carried: bool,
    /// Client 20's first use waits for the key to be resolved here.
    held: bool,
    /// Its question: who answered, and a pin one named.
    asking: Option<(Set, Option<Set>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Keeper {
    promised: Option<Ballot>,
    accepted: Option<(Ballot, Set)>,
    lost: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Idle,
    Preparing {
        ballot: Ballot,
        promised: Set,
        best: Option<(Ballot, Set)>,
    },
    Accepting {
        ballot: Ballot,
        value: Set,
        accepted: Set,
    },
    Certified {
        value: Set,
        done: Set,
        complete: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Proposer {
    bids: u8,
    /// The largest round it has seen.
    round: u8,
    phase: Phase,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Client {
    Waiting,
    Running { set: Set, accepted: Set },
    Ended,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    members: [Member; 5],
    keepers: [Keeper; 4],
    proposers: [Proposer; 2],
    clients: [Client; 2],
    /// Messages in flight, sorted by a hash fixed across runs, no
    /// duplicates.
    net: Vec<(u64, Envelope)>,
    /// The sets certified for epoch 2.
    certs: Vec<Set>,
    /// The first uses that completed: epoch and set.
    firsts: Vec<(u8, Set)>,
    faults: u8,
    amnesia: u8,
    pushed: bool,
    asked: bool,
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// A proposer starts a ballot.
    Propose(u8),
    /// A client starts its first use.
    Start(u8),
    /// A message is handled.
    Deliver(Envelope),
    /// The same, and a copy stays in flight.
    Duplicate(Envelope),
    /// A message is lost.
    Lose(Envelope),
    /// A keeper loses its keeper state.
    Forget(u8),
}

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct StemModel {
    /// The proposers that run: 1, 2 or both.
    pub proposers: Vec<u8>,
    /// Which clients run: 10 at epoch 1, 20 at epoch 2.
    pub clients: [bool; 2],
    /// The ballots each proposer starts at most.
    pub bids: u8,
    /// Losses and duplicates, and keepers that lose their state, in a run.
    pub faults: u8,
    /// Of those, keepers that lose their state.
    pub amnesia: u8,
    /// The planted bug.
    pub mutant: StemMutant,
}

impl StemModel {
    /// The proposers `proposers` and the clients `clients`, without faults.
    pub fn new(proposers: &[u8], clients: [bool; 2]) -> Self {
        Self {
            proposers: proposers.to_vec(),
            clients,
            bids: 1,
            faults: 0,
            amnesia: 0,
            mutant: StemMutant::None,
        }
    }

    /// The acceptances, and promises, that a certificate needs.
    fn need(&self) -> u32 {
        match self.mutant {
            StemMutant::NonQuorumChange => 1,
            _ => majority(T1),
        }
    }

    fn send(w: &mut World, from: u8, to: u8, msg: Msg) {
        let e = Envelope { from, to, msg };
        let k = key(&e);
        if !w.net.iter().any(|(x, y)| *x == k && *y == e) {
            let at = w.net.partition_point(|(x, _)| *x < k);
            w.net.insert(at, (k, e));
        }
    }

    fn remove(w: &mut World, e: &Envelope) {
        w.net.retain(|(_, x)| x != e);
    }

    /// Worker `m` learns of epoch 2 with the set `value`: it stops first
    /// uses at 1, then carries its pin.
    fn learn(&self, w: &mut World, m: u8, value: Set) {
        let node = &mut w.members[m as usize];
        if node.stem >= 2 {
            return;
        }
        node.stem = 2;
        node.t2 = value;
        if T1 & bit(m) == 0 {
            return;
        }
        let fresh = place(value) & !place(T1);
        let pin = node.pin;
        match pin {
            Some(pin) if fresh != 0 && self.mutant != StemMutant::CarrySkipsPin => {
                node.pushing = fresh;
                for to in members(fresh) {
                    Self::send(w, m, to, Msg::Push(pin));
                }
            }
            _ => self.carried_out(w, m),
        }
    }

    /// Worker `m`'s carry is done: it tells the proposers.
    fn carried_out(&self, w: &mut World, m: u8) {
        let node = &mut w.members[m as usize];
        node.done = true;
        let value = node.t2;
        for &p in &self.proposers {
            Self::send(w, m, p, Msg::Done(value));
        }
    }

    /// Worker `m` takes the first use held for client 20 if the key is
    /// resolved there now, or answers with the pin it has.
    fn settle(w: &mut World, m: u8) {
        let node = &mut w.members[m as usize];
        if !node.held {
            return;
        }
        let answer = if let Some(pin) = node.pin {
            Answer::Pinned(pin)
        } else if node.carried {
            node.pin = Some(place(node.t2));
            Answer::Accepted
        } else {
            return;
        };
        node.held = false;
        node.asking = None;
        Self::send(w, m, CLIENTS[1], Msg::Answer(answer));
    }

    /// A first use at `epoch` reaches worker `m`: its answer, or `None`
    /// while it is held.
    fn first(&self, w: &mut World, m: u8, epoch: u8, stem: Set) -> Option<Answer> {
        if let Some(pin) = w.members[m as usize].pin {
            return Some(Answer::Pinned(pin));
        }
        if epoch == 1 {
            let node = &mut w.members[m as usize];
            if node.stem > 1 && self.mutant != StemMutant::FirstUseAfterFreeze {
                return Some(Answer::Newer);
            }
            node.pin = Some(place(T1));
            return Some(Answer::Accepted);
        }
        self.learn(w, m, stem);
        let node = &mut w.members[m as usize];
        if let Some(pin) = node.pin {
            return Some(Answer::Pinned(pin));
        }
        // A member of the set at 1 has been resolved since it entered it.
        if place(T1) & bit(m) != 0 || node.carried {
            node.pin = Some(place(stem));
            return Some(Answer::Accepted);
        }
        node.held = true;
        if node.asking.is_none() {
            node.asking = Some((0, None));
            for to in members(place(T1)) {
                Self::send(w, m, to, Msg::Resolve(stem));
            }
        }
        None
    }

    /// Hands a message to its receiver, and an answer back to the sender.
    fn deliver(&self, w: &mut World, e: Envelope) {
        let (from, to) = (e.from, e.to);
        match e.msg {
            Msg::Prepare(ballot) => {
                let k = &mut w.keepers[to as usize];
                if k.lost {
                    return;
                }
                if k.promised.is_some_and(|p| ballot < p) {
                    let promised = k.promised.unwrap_or_default();
                    self.rejected(w, from, promised);
                } else {
                    k.promised = Some(ballot);
                    let accepted = k.accepted;
                    self.promise(w, from, to, ballot, accepted);
                }
            }
            Msg::Accept(ballot, value) => {
                let k = &mut w.keepers[to as usize];
                if k.lost {
                    return;
                }
                if k.promised.is_some_and(|p| ballot < p) {
                    let promised = k.promised.unwrap_or_default();
                    self.rejected(w, from, promised);
                } else {
                    k.promised = Some(ballot);
                    k.accepted = Some((ballot, value));
                    self.accepted(w, from, to, ballot);
                }
            }
            Msg::Changed(value) => self.learn(w, to, value),
            Msg::Push(pin) => {
                w.pushed = true;
                let node = &mut w.members[to as usize];
                if node.pin.is_none() {
                    node.pin = Some(pin);
                }
                Self::settle(w, to);
                // Taken: the pin is stored.
                let node = &mut w.members[from as usize];
                node.pushing &= !bit(to);
                if node.pushing == 0 && !node.done {
                    self.carried_out(w, from);
                }
            }
            Msg::Done(value) => {
                let p = &mut w.proposers[(to - 1) as usize];
                let Phase::Certified {
                    value: v,
                    done,
                    complete,
                } = &mut p.phase
                else {
                    return;
                };
                if *v != value || *complete {
                    return;
                }
                *done |= bit(from);
                if *done & T1 == T1 {
                    *complete = true;
                    for m in members(value) {
                        Self::send(w, to, m, Msg::Carried);
                    }
                }
            }
            Msg::Carried => {
                w.members[to as usize].carried = true;
                Self::settle(w, to);
            }
            Msg::First(epoch, stem) => {
                if let Some(answer) = self.first(w, to, epoch, stem) {
                    Self::answer(w, from, to, answer);
                }
            }
            Msg::Resolve(stem) => {
                self.learn(w, to, stem);
                let pin = w.members[to as usize].pin;
                let asker = &mut w.members[from as usize];
                let Some((answered, found)) = &mut asker.asking else {
                    return;
                };
                *answered |= bit(to);
                *found = (*found).or(pin);
                if answered.count_ones() < majority(place(T1)) {
                    return;
                }
                let found = *found;
                asker.asking = None;
                w.asked = true;
                match found {
                    Some(pin) => asker.pin = Some(pin),
                    None => asker.carried = true,
                }
                Self::settle(w, from);
            }
            Msg::Answer(answer) => Self::answer(w, to, from, answer),
        }
    }

    fn rejected(&self, w: &mut World, p: u8, promised: Ballot) {
        let pr = &mut w.proposers[(p - 1) as usize];
        pr.round = pr.round.max(promised.0);
        if matches!(pr.phase, Phase::Preparing { .. } | Phase::Accepting { .. }) {
            pr.phase = Phase::Idle;
        }
    }

    fn promise(
        &self,
        w: &mut World,
        p: u8,
        keeper: u8,
        ballot: Ballot,
        accepted: Option<(Ballot, Set)>,
    ) {
        let need = self.need();
        let own = PROPOSALS[(p - 1) as usize];
        let pr = &mut w.proposers[(p - 1) as usize];
        let Phase::Preparing {
            ballot: b,
            promised,
            best,
        } = &mut pr.phase
        else {
            return;
        };
        if *b != ballot {
            return;
        }
        *promised |= bit(keeper);
        if let Some(a) = accepted
            && (*best).is_none_or(|x| a.0 > x.0)
        {
            *best = Some(a);
        }
        if promised.count_ones() < need {
            return;
        }
        let value = (*best).map_or(own, |(_, v)| v);
        pr.phase = Phase::Accepting {
            ballot,
            value,
            accepted: 0,
        };
        for k in members(T1) {
            Self::send(w, p, k, Msg::Accept(ballot, value));
        }
    }

    fn accepted(&self, w: &mut World, p: u8, keeper: u8, ballot: Ballot) {
        let need = self.need();
        let pr = &mut w.proposers[(p - 1) as usize];
        let Phase::Accepting {
            ballot: b,
            value,
            accepted,
        } = &mut pr.phase
        else {
            return;
        };
        if *b != ballot {
            return;
        }
        *accepted |= bit(keeper);
        if accepted.count_ones() < need {
            return;
        }
        let value = *value;
        pr.phase = Phase::Certified {
            value,
            done: 0,
            complete: false,
        };
        w.certs.push(value);
        for m in members(T1 | value) {
            Self::send(w, p, m, Msg::Changed(value));
        }
    }

    /// Client `c` takes member `m`'s answer.
    fn answer(w: &mut World, c: u8, m: u8, answer: Answer) {
        let Some(i) = CLIENTS.iter().position(|&x| x == c) else {
            return;
        };
        let Client::Running { set, accepted } = &mut w.clients[i] else {
            return;
        };
        match answer {
            Answer::Accepted => {
                *accepted |= bit(m);
                if accepted.count_ones() >= majority(*set) {
                    let set = *set;
                    w.firsts.push((i as u8 + 1, set));
                    w.clients[i] = Client::Ended;
                }
            }
            Answer::Pinned(pin) if pin == *set => {}
            Answer::Pinned(_) | Answer::Newer => w.clients[i] = Client::Ended,
        }
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let workers: Vec<String> = (1..=4)
            .map(|m| {
                let n = &w.members[m];
                format!(
                    "w{m}@{} pin {:?}{}{}",
                    n.stem,
                    n.pin,
                    if n.done { " done" } else { "" },
                    if n.carried { " carried" } else { "" }
                )
            })
            .collect();
        format!(
            "{} | certs {:?} | firsts {:?}",
            workers.join(", "),
            w.certs,
            w.firsts
        )
    }
}

impl Model for StemModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut members: [Member; 5] = Default::default();
        for m in &mut members {
            m.stem = 1;
        }
        let proposer = Proposer {
            bids: self.bids,
            round: 0,
            phase: Phase::Idle,
        };
        vec![World {
            members,
            keepers: Default::default(),
            proposers: [proposer.clone(), proposer],
            clients: [Client::Waiting, Client::Waiting],
            net: Vec::new(),
            certs: Vec::new(),
            firsts: Vec::new(),
            faults: self.faults,
            amnesia: self.amnesia,
            pushed: false,
            asked: false,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        for &p in &self.proposers {
            let pr = &w.proposers[(p - 1) as usize];
            if pr.phase == Phase::Idle && pr.bids > 0 {
                actions.push(Action::Propose(p));
            }
        }
        for (i, &c) in CLIENTS.iter().enumerate() {
            let ready = i == 0 || !w.certs.is_empty();
            if self.clients[i] && w.clients[i] == Client::Waiting && ready {
                actions.push(Action::Start(c));
            }
        }
        if w.faults > 0 && w.amnesia > 0 {
            for k in members(T1) {
                if !w.keepers[k as usize].lost {
                    actions.push(Action::Forget(k));
                }
            }
        }
        for (_, e) in &w.net {
            actions.push(Action::Deliver(*e));
            if w.faults > 0 {
                actions.push(Action::Duplicate(*e));
                actions.push(Action::Lose(*e));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Propose(p) => {
                let pr = &mut w.proposers[(p - 1) as usize];
                pr.bids -= 1;
                pr.round += 1;
                let ballot = (pr.round, p);
                pr.phase = Phase::Preparing {
                    ballot,
                    promised: 0,
                    best: None,
                };
                for k in members(T1) {
                    Self::send(&mut w, p, k, Msg::Prepare(ballot));
                }
            }
            Action::Start(c) => {
                let i = CLIENTS.iter().position(|&x| x == c)?;
                let (epoch, stem) = match i {
                    0 => (1, T1),
                    _ => (2, *w.certs.first()?),
                };
                let set = place(stem);
                w.clients[i] = Client::Running { set, accepted: 0 };
                for m in members(set) {
                    Self::send(&mut w, c, m, Msg::First(epoch, stem));
                }
            }
            Action::Deliver(e) => {
                Self::remove(&mut w, &e);
                self.deliver(&mut w, e);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                Self::remove(&mut w, &e);
            }
            Action::Forget(k) => {
                w.faults -= 1;
                w.amnesia -= 1;
                let keeper = &mut w.keepers[k as usize];
                keeper.promised = None;
                keeper.accepted = None;
                keeper.lost = self.mutant != StemMutant::AmnesiacKeeperVotes;
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "every certificate of an epoch names one set",
                |_, w: &World| w.certs.iter().all(|&c| c == w.certs[0]),
            ),
            Property::always("a key has at most one first set", |_, w: &World| {
                w.firsts.iter().all(|&(_, s)| s == w.firsts[0].1)
            }),
            Property::sometimes("a first use completes at epoch 1", |_, w: &World| {
                w.firsts.iter().any(|&(e, _)| e == 1)
            }),
            Property::sometimes("a first use completes at epoch 2", |_, w: &World| {
                w.firsts.iter().any(|&(e, _)| e == 2)
            }),
            Property::sometimes("a change completes", |_, w: &World| {
                w.proposers
                    .iter()
                    .any(|p| matches!(p.phase, Phase::Certified { complete: true, .. }))
            }),
            Property::sometimes("a pin is pushed", |_, w: &World| w.pushed),
            Property::sometimes("a newcomer resolves the key by asking", |_, w: &World| {
                w.asked
            }),
        ]
    }
}
