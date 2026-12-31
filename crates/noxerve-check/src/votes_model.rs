//! A Stateright model of one candidate without rivals, over the real
//! [`HoldCandidate`] and [`HoldVoter`]: how its attempts end.
//!
//! # What is modelled
//!
//! - **Time.** There is none. At any moment, any message in flight may
//!   arrive, or membership's heartbeat may come
//!   ([`HoldCandidate::heartbeat`]), with the candidate told to go on
//!   ([`HoldCandidate::resume`]). So a voter takes any number of heartbeats
//!   to answer.
//! - **Deaths.** Up to [`VotesModel::deaths`] voters stop for good.
//! - **Losses.** Up to [`VotesModel::losses`] answers are lost.
//! - **Cuts.** Up to [`VotesModel::cuts`] times, the candidate is cut off
//!   from every voter, as a degraded worker is, and later reaches them again.
//!   What is in flight then is lost.
//! - **No way.** A request to a voter that is dead, or while the candidate is
//!   cut off, arrives nowhere: the links say so, after any number of rounds
//!   ([`HoldCandidate::unreachable`]).
//! - **Closed links.** Links lose nothing unless they close: a lost answer,
//!   a cut and a death close the link, and both ends hear it at once
//!   ([`HoldCandidate::link_closed`], [`HoldVoter::link_closed`]). Once a
//!   cut is mended, the candidate hears that the voters are back
//!   ([`HoldCandidate::voter_back`]).
//!
//! What is in flight about a round that ended is dropped, but for requests
//! that a live voter may still take: the candidate counts none of it.
//!
//! A run ends once the candidate has the hold, or after
//! [`VotesModel::rounds`] of its requests.
//!
//! # Properties
//!
//! - always: with no deaths, losses or cuts, the first attempt is the only
//!   one, however slow the voters are;
//! - always: no attempt ends without the hold while a majority of the voters
//!   has voted in its round or still can;
//! - leads to: once the faults are over, with a majority alive, the candidate
//!   gets the hold;
//! - leads to: an attempt without a majority to reach ends.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{
    HoldCandidate, HoldConfig, HoldVoter, Instance, Output, RoundId, SignedReply,
};
use stateright::{Fairness, Model, Property};

use crate::flight::Pool;
use crate::hold_model::{Envelope, Msg};
use crate::{MODEL, ModelKey, Mutant, answer};

/// The candidate's worker id.
const ASKS: WorkerId = 10;

/// The rounds in which the candidate gets the hold once the faults are over:
/// those of an attempt under way that ends for what the links said before,
/// of its release, and of the next attempt.
const LEFT: u64 = 6;

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    voters: Vec<HoldVoter>,
    /// The voters that stopped for good.
    pub dead: BTreeSet<WorkerId>,
    /// The candidate.
    pub candidate: HoldCandidate,
    /// The candidate is cut off from every voter.
    pub cut: bool,
    net: Pool<Envelope>,
    losses: u8,
    cuts: u8,
    /// The newest round the candidate asked in.
    pub round: u64,
    /// Attempts begun so far.
    pub attempts: u64,
    /// Rounds since the attempt began, up to the planted deadline.
    age: u64,
    /// The round the candidate asks in now, the voters whose yes arrived in
    /// it, and those that can no longer vote in it.
    asks: RoundId,
    voted: BTreeSet<WorkerId>,
    out: BTreeSet<WorkerId>,
    /// An attempt ended without the hold while enough voters had voted or
    /// still could.
    pub hasty: bool,
}

impl World {
    fn holds(&self) -> bool {
        self.candidate.holding().is_some()
    }

    /// The voters that have voted in the round under way or still can.
    fn able(&self) -> usize {
        let able = (1..=3).filter(|v| self.voted.contains(v) || !self.out.contains(v));
        able.count()
    }
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// A message arrives, or the links find no way for it.
    Deliver(Envelope),
    /// An answer is lost.
    Lose(Envelope),
    /// The candidate takes a round.
    Tick,
    /// A voter stops for good.
    Die(WorkerId),
    /// The candidate is cut off.
    Cut,
    /// The candidate reaches the voters again.
    Mend,
}

/// The model: the faults allowed, and the planted bug, if any.
#[derive(Clone, Debug)]
pub struct VotesModel {
    /// Voters that may stop for good.
    pub deaths: usize,
    /// Answers that may be lost.
    pub losses: u8,
    /// How often the candidate may be cut off.
    pub cuts: u8,
    /// The candidate starts no attempt after this many of its rounds.
    pub rounds: u64,
    /// A planted bug, or none: [`Mutant::Deadline`] or
    /// [`Mutant::DeafToLinks`].
    pub mutant: Mutant,
}

impl VotesModel {
    /// Three voters, and the faults given.
    pub fn new(deaths: usize, losses: u8, cuts: u8) -> Self {
        Self {
            deaths,
            losses,
            cuts,
            rounds: 8,
            mutant: Mutant::None,
        }
    }

    fn config() -> HoldConfig {
        HoldConfig::new([1, 2, 3])
            .expect("three voters")
            .with_scheme(MODEL)
    }

    fn outputs(w: &mut World, was: bool, out: Vec<Output>) {
        w.hasty |= was && !w.candidate.is_attempting() && !w.holds() && w.able() >= 2;
        for o in out {
            if let Output::Request(to, request) = o {
                w.round = w.round.max(request.round().seq);
                if request.round() != w.asks {
                    w.asks = request.round();
                    w.voted.clear();
                    w.out.clear();
                    Self::forget(w);
                }
                w.net.insert(Envelope {
                    from: ASKS,
                    to,
                    msg: Msg::Request(request),
                });
            }
        }
        if w.candidate.is_attempting() && !was {
            w.attempts += 1;
            w.age = 0;
        }
    }

    /// Drops what is in flight about rounds that ended, but for requests to
    /// voters that may still take them: the candidate counts none of it.
    fn forget(w: &mut World) {
        let stale = |e: &&Envelope| match &e.msg {
            Msg::Reply(reply, ..) => reply.reply.round() != w.asks,
            Msg::Request(request) => request.round() != w.asks && (w.cut || w.dead.contains(&e.to)),
            _ => false,
        };
        let stale: Vec<Envelope> = w.net.all().filter(stale).cloned().collect();
        for e in &stale {
            w.net.remove(e);
        }
    }

    fn no_way(&self, w: &mut World, voter: WorkerId, round: RoundId) {
        if self.mutant == Mutant::DeafToLinks {
            return;
        }
        if round == w.asks {
            w.out.insert(voter);
        }
        let was = w.candidate.is_attempting();
        let out = w.candidate.unreachable(voter, round);
        Self::outputs(w, was, out);
    }

    /// The link between the candidate and `voter` closed: both hear it.
    fn closed(&self, w: &mut World, voter: WorkerId) {
        if self.mutant == Mutant::DeafToLinks {
            return;
        }
        w.voters[voter as usize - 1].link_closed(ASKS, 0);
        let was = w.candidate.is_attempting();
        let out = w.candidate.link_closed(voter);
        Self::outputs(w, was, out);
    }
}

/// Whether a majority of the voters can be reached.
fn majority(w: &World) -> bool {
    !w.cut && w.dead.len() <= 1
}

impl Model for VotesModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        vec![World {
            voters: vec![HoldVoter::new(); 3],
            dead: BTreeSet::new(),
            candidate: HoldCandidate::new(ASKS, 1, Self::config(), 0),
            cut: false,
            net: Pool::default(),
            losses: self.losses,
            cuts: self.cuts,
            round: 0,
            attempts: 0,
            age: 0,
            asks: RoundId::default(),
            voted: BTreeSet::new(),
            out: BTreeSet::new(),
            hasty: false,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        if w.holds() {
            return;
        }
        for e in w.net.all() {
            actions.push(Action::Deliver(e.clone()));
            if w.losses > 0 && matches!(e.msg, Msg::Reply(..)) {
                actions.push(Action::Lose(e.clone()));
            }
        }
        if !w.candidate.is_idle() || w.round < self.rounds {
            actions.push(Action::Tick);
        }
        for v in 1..=3 {
            if w.dead.len() < self.deaths && !w.dead.contains(&v) {
                actions.push(Action::Die(v));
            }
        }
        if w.cut {
            actions.push(Action::Mend);
        } else if w.cuts > 0 {
            actions.push(Action::Cut);
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Deliver(e) => {
                w.net.remove(&e);
                match e.msg {
                    Msg::Request(request) if w.cut || w.dead.contains(&e.to) => {
                        self.no_way(&mut w, e.to, request.round());
                    }
                    Msg::Request(request) => {
                        let voter = &mut w.voters[e.to as usize - 1];
                        voter.lifetime(ASKS, 1);
                        let reply = answer(self.mutant, voter, ASKS, 0, &request, false);
                        let (instance, key) = (Instance::default(), ModelKey(e.to));
                        let signed = SignedReply::sign(reply, ASKS, &instance, 0, 0, &key);
                        w.net.insert(Envelope {
                            from: e.to,
                            to: ASKS,
                            msg: Msg::Reply(signed, 0, Vec::new()),
                        });
                        Self::forget(&mut w);
                    }
                    Msg::Reply(reply, ..) => {
                        let was = w.candidate.is_attempting();
                        if reply.reply.round() == w.asks {
                            // Without a rival, no voter refuses.
                            w.voted.insert(e.from);
                        }
                        let out = w.candidate.handle(e.from, reply);
                        Self::outputs(&mut w, was, out);
                    }
                    Msg::Peer(_)
                    | Msg::Effect(_)
                    | Msg::Withdraw(_)
                    | Msg::Recover
                    | Msg::Recovery(_) => {}
                }
            }
            Action::Lose(e) => {
                w.losses -= 1;
                w.net.remove(&e);
                self.closed(&mut w, e.from);
            }
            Action::Tick => {
                let was = w.candidate.is_attempting();
                let late = self.mutant == Mutant::Deadline && was && w.age >= 3;
                let out = if late {
                    w.candidate.abandon()
                } else {
                    let mut out = w.candidate.heartbeat();
                    out.extend(w.candidate.resume());
                    out
                };
                if self.mutant == Mutant::Deadline {
                    w.age += 1;
                }
                Self::outputs(&mut w, was, out);
            }
            Action::Die(v) => {
                w.dead.insert(v);
                Self::forget(&mut w);
                self.closed(&mut w, v);
            }
            Action::Cut => {
                w.cut = true;
                w.cuts -= 1;
                let lost: Vec<Envelope> = (w.net.all())
                    .filter(|e| matches!(e.msg, Msg::Reply(..)))
                    .cloned()
                    .collect();
                for e in &lost {
                    w.net.remove(e);
                }
                Self::forget(&mut w);
                for v in 1..=3 {
                    self.closed(&mut w, v);
                }
            }
            Action::Mend => {
                w.cut = false;
                if self.mutant != Mutant::DeafToLinks {
                    let alive: Vec<WorkerId> = (1..=3).filter(|v| !w.dead.contains(v)).collect();
                    for v in alive {
                        let was = w.candidate.is_attempting();
                        let out = w.candidate.voter_back(v);
                        Self::outputs(&mut w, was, out);
                    }
                }
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "without faults, one attempt is enough",
                |m: &Self, w: &World| {
                    let faults = !w.dead.is_empty() || w.losses < m.losses || w.cuts < m.cuts;
                    faults || w.attempts <= 1
                },
            ),
            Property::always(
                "no attempt ends while enough voters voted or can",
                |_, w: &World| !w.hasty,
            ),
            Property::leads_to(
                "once the faults are over, the candidate gets the hold",
                |m: &Self, w: &World| {
                    let over = w.losses == 0 && w.cuts == 0 && w.dead.len() == m.deaths;
                    over && majority(w) && w.round + LEFT <= m.rounds
                },
                |_, w: &World| w.holds(),
            ),
            Property::leads_to(
                "an attempt without a majority to reach ends",
                |_, w: &World| !majority(w) && w.candidate.is_attempting(),
                |_, w: &World| !w.candidate.is_attempting() || majority(w),
            ),
            Property::sometimes("the hold is had with a voter dead", |_, w: &World| {
                w.holds() && !w.dead.is_empty()
            }),
        ]
    }

    fn fairness(&self) -> Vec<Fairness<Self>> {
        // Every request and every answer arrives in the end, voter by voter,
        // and the candidate's rounds go on.
        fn to(a: &Action, v: WorkerId) -> bool {
            matches!(a, Action::Deliver(e) if e.to == v)
        }
        fn from(a: &Action, v: WorkerId) -> bool {
            matches!(a, Action::Deliver(e) if e.from == v)
        }
        vec![
            Fairness::weak(|_, a| to(a, 1)),
            Fairness::weak(|_, a| to(a, 2)),
            Fairness::weak(|_, a| to(a, 3)),
            Fairness::weak(|_, a| from(a, 1)),
            Fairness::weak(|_, a| from(a, 2)),
            Fairness::weak(|_, a| from(a, 3)),
            Fairness::weak(|_, a| *a == Action::Tick),
        ]
    }
}
