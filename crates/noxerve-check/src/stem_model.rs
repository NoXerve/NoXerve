//! A Stateright model of the stem set's keepers agreeing on a change
//! (docs/protocol.md, section 9.5, "Stem set", rules 3, 4 and 10).
//!
//! The stem set is designed and not built yet, so this model states the
//! protocol's rules itself, where the other models drive the real state
//! machines. Once the runtime has the stem's state machines, the model is
//! to drive those instead, and its planted bugs move into them. What the
//! change does to the first sets of objects is
//! [`outcome_model`](crate::outcome_model)'s.
//!
//! # What is modelled
//!
//! - Workers 1, 2 and 3 are the stem set at epoch 1, and its keepers.
//!   Worker 4 joined since. Proposer 1 proposes the set with worker 4
//!   taken in; proposer 2 the set with worker 4 taken in and worker 3
//!   dropped, as a keeper does whose view holds worker 3 no more.
//! - Each runs single-decree Paxos in the slot of epoch 2 on the keepers,
//!   with at most [`StemModel::bids`] ballots. A certificate is a write
//!   quorum of acceptances. The completion's slot is the same Paxos on the
//!   next keepers, and is not modelled again.
//! - The messages in flight are a set: any can be handled next. A
//!   request's answer reaches its sender in the same step; a request can
//!   be lost, or handled with a copy left in flight.
//! - Losses and duplicates count against [`StemModel::faults`];
//!   [`StemModel::amnesia`] keepers may lose their state. A keeper that
//!   lost it answers no `prepare` or `accept` in the open slot again.
//!
//! # Properties
//!
//! - always: every certificate of the slot names one set;
//! - sometimes: a change is certified (the model is not vacuous).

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

fn majority(s: Set) -> u32 {
    s.count_ones() / 2 + 1
}

/// A bug planted in the model, to show that the model finds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StemMutant {
    /// No planted bug.
    #[default]
    None,
    /// A proposer certifies a change on one keeper's promise and
    /// acceptance.
    NonQuorumChange,
    /// A keeper that lost its state answers `prepare` and `accept` from
    /// nothing.
    AmnesiacKeeperVotes,
}

/// A ballot: a round, then the proposer.
pub type Ballot = (u8, u8);

/// A message in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// To a keeper: phase 1.
    Prepare(Ballot),
    /// To a keeper: phase 2, with the change.
    Accept(Ballot, Set),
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
    Certified,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Proposer {
    bids: u8,
    /// The largest round it has seen.
    round: u8,
    phase: Phase,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    keepers: [Keeper; 4],
    proposers: [Proposer; 2],
    /// Messages in flight, sorted by a hash fixed across runs, no
    /// duplicates.
    net: Vec<(u64, Envelope)>,
    /// The sets certified for epoch 2.
    certs: Vec<Set>,
    faults: u8,
    amnesia: u8,
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// A proposer starts a ballot.
    Propose(u8),
    /// A message is handled.
    Deliver(Envelope),
    /// The same, and a copy stays in flight.
    Duplicate(Envelope),
    /// A message is lost.
    Lose(Envelope),
    /// A keeper loses its state.
    Forget(u8),
}

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct StemModel {
    /// The proposers that run: 1, 2 or both.
    pub proposers: Vec<u8>,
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
    /// The proposers `proposers`, one ballot each, without faults.
    pub fn new(proposers: &[u8]) -> Self {
        Self {
            proposers: proposers.to_vec(),
            bids: 1,
            faults: 0,
            amnesia: 0,
            mutant: StemMutant::None,
        }
    }

    /// The promises, and acceptances, that a certificate needs.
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

    fn deliver(&self, w: &mut World, e: Envelope) {
        let (from, to) = (e.from, e.to);
        let ballot = match e.msg {
            Msg::Prepare(b) | Msg::Accept(b, _) => b,
        };
        let k = &mut w.keepers[to as usize];
        if k.lost {
            return;
        }
        if let Some(p) = k.promised
            && ballot < p
        {
            self.rejected(w, from, p);
            return;
        }
        k.promised = Some(ballot);
        match e.msg {
            Msg::Prepare(_) => {
                let accepted = k.accepted;
                self.promise(w, from, to, ballot, accepted);
            }
            Msg::Accept(_, value) => {
                k.accepted = Some((ballot, value));
                self.accepted(w, from, to, ballot);
            }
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
        pr.phase = Phase::Certified;
        w.certs.push(value);
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let keepers: Vec<String> = members(T1)
            .map(|k| {
                let s = &w.keepers[k as usize];
                format!(
                    "k{k} promised {:?} accepted {:?}{}",
                    s.promised,
                    s.accepted,
                    if s.lost { " lost" } else { "" }
                )
            })
            .collect();
        format!("{} | certs {:?}", keepers.join(", "), w.certs)
    }
}

impl Model for StemModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let proposer = Proposer {
            bids: self.bids,
            round: 0,
            phase: Phase::Idle,
        };
        vec![World {
            keepers: Default::default(),
            proposers: [proposer.clone(), proposer],
            net: Vec::new(),
            certs: Vec::new(),
            faults: self.faults,
            amnesia: self.amnesia,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        for &p in &self.proposers {
            let pr = &w.proposers[(p - 1) as usize];
            if pr.phase == Phase::Idle && pr.bids > 0 {
                actions.push(Action::Propose(p));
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
            Action::Deliver(e) => {
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.net.retain(|(_, x)| *x != e);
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
                "every certificate of a slot names one set",
                |_, w: &World| w.certs.iter().all(|&c| c == w.certs[0]),
            ),
            Property::sometimes("a change is certified", |_, w: &World| !w.certs.is_empty()),
        ]
    }
}
