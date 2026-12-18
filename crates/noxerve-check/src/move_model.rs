//! A Stateright model of a move of a hold's voter set, over the real
//! [`HoldVoter`], [`HoldCandidate`], [`Mover`] and [`Fence`].
//!
//! # What is modelled
//!
//! - **Voters.** Every voter starts pinned to the old set `V`, as the
//!   voters of workers that joined later are once they have caught up.
//!   A candidate's request reaches a voter's [`HoldVoter`] only if both use
//!   one set, as the runtime library's pin check lets it. A voter pinned to
//!   a set that the request's set moved to names the moves to the
//!   candidate; a voter pinned to an older set of the candidate's moves is
//!   sent them by the candidate, as an install.
//! - **Candidates.** Each is the real [`HoldCandidate`] over `V`. The first
//!   holds the hold at the start, under a certificate of `V`; the other
//!   contends. A candidate learns the moves from a voter or from a mover
//!   that ended, and follows them ([`HoldCandidate::moved`]).
//! - **Movers.** Each is the real [`Mover`] of `V` to a set of its own,
//!   started at any point between rounds, under ballots that compete. A
//!   mover refused by a larger ballot, or that gave up, moves once more
//!   under a ballot above every one it saw. A mover that ended sends the
//!   moves to the candidates and to the sink, over the lossy network.
//! - **Sink.** A real [`Fence`] pinned to the keys of `V`. A holder sends it
//!   one effect per tenure and set, with its certificate either as it is
//!   or without its moves, so that a certificate of a new set can arrive
//!   before the moves do.
//! - **Faults.** Each message, when its turn comes, is delivered,
//!   postponed to a later round, lost, or delivered with a copy left in
//!   flight; a voter may crash once, keeping what it stored, and start
//!   again. Every fault counts against one budget, [`MoveModel::faults`].
//! - **Losses of state.** A voter may come back without its state
//!   ([`MoveModel::losses`]), in a new incarnation, told of the old set
//!   `V` only, however far the hold has moved: it recovers
//!   ([`VoterRecovery`]) before it votes or takes part in a move. As many
//!   may be without state at once as the hold bears: fewer than a quorum's
//!   worth of each set, `V` until a quorum of the new set is installed, and
//!   every set a mover moves to. Or the voters that join start without
//!   their state ([`MoveModel::joiners_lost`]), and begin to recover
//!   together, at any time.
//!
//! # Properties
//!
//! - always: each epoch is acquired by one candidate at most;
//! - always: a voter frozen by a move grants and confirms nothing on its
//!   old set: a holder's confirm during the freeze is refused (`Moving`),
//!   never a success on `V`;
//! - always: every move of `V` that any voter or mover holds moves it to
//!   one set;
//! - always: a voter freezes its set only for a move to a set of which a
//!   quorum could vote, at some time before;
//! - always: the sink never takes an older epoch than one it took, takes
//!   one holder per epoch, and takes a certificate of a new set for an
//!   epoch it has not taken only once it took the moves to it;
//! - sometimes: the hold moved; a voter of both sets, frozen on `V`, was
//!   installed on the new set; a mover was refused by a larger ballot; the
//!   holder's confirm was refused with `Moving`; the holder confirmed its
//!   epoch on the new set; a new epoch was acquired on the new set; the
//!   sink refused a certificate of the new set and took one later.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    Ballot, Certificate, Fence, FenceRefusal, HoldCandidate, HoldConfig, HoldEvent, HoldReply,
    HoldRequest, HoldVoter, Instance, MoveCertificate, MoveContext, MoveDurable, MoveOutcome,
    MoveReply, MoveRequest, Mover, Output, PeerMessage, RecoveryAnswer, SignedReply, VoterDurable,
    VoterRecovery, VoterSet, recovering,
};
use stateright::{Model, Property};

use crate::{MODEL, ModelKey, Mutant, answer};

/// The recoveries a voter recorded, with the incarnation of each.
type Recorded = Vec<(WorkerId, u64)>;

/// What a voter that lost its state knows of moves.
static NOTHING: MoveDurable = MoveDurable {
    promised: Ballot { round: 0, mover: 0 },
    sealed: None,
    moves: Vec::new(),
};

/// The member that takes the holders' effects.
pub const SINK: WorkerId = 0;

/// Rounds a mover resends its requests after, and gives up after.
const RESEND: u64 = 1;
const ATTEMPT: u64 = 4;

/// A message in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a candidate to a voter, for the candidate's set.
    Request(Vec<WorkerId>, HoldRequest),
    /// From a voter to a candidate, signed, with the voter's incarnation
    /// and the recoveries it recorded.
    Reply(SignedReply, u64, Recorded),
    /// From a voter that recovers, in this incarnation, to one of the set
    /// it reads.
    Recover(u64, Vec<WorkerId>),
    /// The answer, with the incarnation and the set of the request.
    Recovery(u64, Vec<WorkerId>, RecoveryAnswer),
    /// Between candidates.
    Peer(PeerMessage),
    /// From a mover, or a candidate that installs, to a voter.
    Move(MoveRequest),
    /// From a voter to a mover, with its incarnation and the recoveries it
    /// recorded.
    MoveReply(MoveReply, u64, Recorded),
    /// The moves, from a voter or a mover that ended, to a candidate or the
    /// sink.
    Moved(Vec<MoveCertificate>),
    /// An effect of a holder, under this certificate, to the sink.
    Effect(Certificate),
}

/// A message with its sender and receiver.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sender.
    pub from: WorkerId,
    /// The receiver.
    pub to: WorkerId,
    /// The message.
    pub msg: Msg,
}

/// The messages in flight, in one fixed order, each marked if postponed to
/// the next round.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Net(Vec<(u64, Envelope, bool)>);

impl Net {
    fn key(e: &Envelope) -> u64 {
        let mut h = DefaultHasher::new();
        e.hash(&mut h);
        h.finish()
    }

    fn find(&self, e: &Envelope) -> Result<usize, usize> {
        let key = Self::key(e);
        self.0.binary_search_by(|(k, x, _)| {
            k.cmp(&key).then_with(|| {
                if x == e {
                    std::cmp::Ordering::Equal
                } else {
                    format!("{x:?}").cmp(&format!("{e:?}"))
                }
            })
        })
    }

    fn insert(&mut self, e: Envelope) {
        if let Err(i) = self.find(&e) {
            self.0.insert(i, (Self::key(&e), e, false));
        }
    }

    fn remove(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0.remove(i);
        }
    }

    /// Puts `e` in flight for the next round.
    fn insert_later(&mut self, e: Envelope) {
        if let Err(i) = self.find(&e) {
            self.0.insert(i, (Self::key(&e), e, true));
        }
    }

    fn postpone(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0[i].2 = true;
        }
    }

    fn next(&self) -> Option<&Envelope> {
        self.0
            .iter()
            .find(|(_, _, later)| !later)
            .map(|(_, e, _)| e)
    }

    fn new_round(&mut self) {
        for entry in &mut self.0 {
            entry.2 = false;
        }
    }
}

/// A voter, with the set it is pinned to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Voter {
    Up(HoldVoter, Vec<WorkerId>),
    Down(VoterDurable, MoveDurable, Vec<WorkerId>),
    /// Back without its state.
    Recovering(VoterRecovery),
}

impl Voter {
    fn set(&self) -> &[WorkerId] {
        match self {
            Self::Up(_, s) | Self::Down(_, _, s) => s,
            Self::Recovering(_) => &[],
        }
    }

    fn moving(&self) -> &MoveDurable {
        match self {
            Self::Up(v, _) => v.moving(),
            Self::Down(_, m, _) => m,
            Self::Recovering(_) => &NOTHING,
        }
    }

    fn durable(&self) -> VoterDurable {
        match self {
            Self::Up(v, _) => v.durable(),
            Self::Down(d, _, _) => *d,
            Self::Recovering(_) => VoterDurable::default(),
        }
    }

    fn is_recovering(&self) -> bool {
        matches!(self, Self::Recovering(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateNode {
    candidate: HoldCandidate,
    /// It has taken its round in this model round.
    ticked: bool,
    /// The epochs and sets it sent an effect under, with its
    /// certificate's moves or without them.
    acted: BTreeSet<(Stamp, Vec<WorkerId>, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MoverNode {
    mover: Option<Mover>,
    /// It has taken its round in this model round.
    ticked: bool,
    /// Moves it may still start, the first included.
    starts: u8,
    /// The largest ballot it has seen refused by.
    seen: Ballot,
    /// It ended with the moves.
    done: bool,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    /// Rounds so far.
    pub round: u64,
    voters: Vec<Voter>,
    /// Each voter's incarnation, and the recoveries it recorded.
    lives: Vec<u64>,
    recorded: Vec<BTreeMap<WorkerId, u64>>,
    /// The voters that could vote at some time.
    resolved: BTreeSet<WorkerId>,
    candidates: Vec<CandidateNode>,
    movers: Vec<MoverNode>,
    net: Net,
    sink: Fence<u64>,
    faults: u8,
    losses: u8,
    /// The voters without state that do not ask for it yet.
    asleep: BTreeSet<WorkerId>,
    crashed: bool,
    released: bool,
    /// The holder of each epoch acquired.
    pub epochs: BTreeMap<Stamp, WorkerId>,
    /// Two candidates acquired one epoch.
    pub shared: bool,
    /// A voter frozen by a move voted on its old set.
    pub frozen_voted: bool,
    /// A voter froze its set for a set of which no quorum ever could vote.
    pub frozen_unready: bool,
    /// A voter that had lost its state recovered.
    pub recovered: bool,
    /// The sets that moves of the first set name.
    pub targets: BTreeSet<Vec<WorkerId>>,
    /// The sink took an older epoch than one it took before.
    pub sink_regressed: bool,
    /// The sink took two holders in one epoch.
    pub sink_split: bool,
    /// The sink took a certificate of a set it had not followed the moves
    /// to, for an epoch and holder it had not taken.
    pub sink_unmoved: bool,
    /// The holder of each epoch the sink took.
    sink_took: BTreeMap<Stamp, u64>,
    /// Some voter installed a move.
    pub moved: bool,
    /// A voter of both sets was frozen on the old one.
    frozen_both: BTreeSet<WorkerId>,
    /// A voter of both sets, frozen on the old one, was installed on the
    /// new one.
    pub frozen_then_installed: bool,
    /// A mover was refused by a larger ballot.
    pub outbid: bool,
    /// A holder's request was refused with `Moving`.
    pub refused_moving: bool,
    /// A holder confirmed its epoch on a set it moved to.
    pub confirmed_after_move: bool,
    /// An epoch was acquired on a set the hold moved to.
    pub acquired_after_move: bool,
    /// The sink refused a certificate of a set the hold moved to.
    pub sink_refused_new: bool,
    /// ... and later took one.
    pub sink_took_new_after_refusal: bool,
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The next round begins.
    Round,
    /// The next message is delivered.
    Deliver(Envelope),
    /// The next message waits for a later round.
    Postpone(Envelope),
    /// The next message is delivered, and a copy stays in flight.
    Duplicate(Envelope),
    /// The next message is lost.
    Lose(Envelope),
    /// A candidate takes its round.
    Tick(WorkerId),
    /// A mover takes its round.
    TickMover(WorkerId),
    /// A mover starts its first move.
    Start(WorkerId),
    /// The holder sends an effect to the sink, with its certificate's
    /// moves or without them.
    Act(WorkerId, bool),
    /// The holder lets go of the hold.
    Release(WorkerId),
    /// A voter crashes.
    Crash(WorkerId),
    /// A crashed voter starts again with what it stored.
    Restart(WorkerId),
    /// A voter comes back without its state.
    Forget(WorkerId),
    /// The voters that join begin to recover.
    Wake,
}

/// The move model: the sets, the movers, the bounds and the fault budget.
#[derive(Clone, Debug)]
pub struct MoveModel {
    /// Every voter of any set.
    pub voters: Vec<WorkerId>,
    /// The set that moves.
    pub from: Vec<WorkerId>,
    /// The movers, each with the set it moves to.
    pub movers: Vec<(WorkerId, Vec<WorkerId>)>,
    /// The candidates, best rank first: the first holds at the start.
    pub candidates: Vec<WorkerId>,
    /// The run ends at this round.
    pub horizon: u64,
    /// Faults of any kind per run.
    pub faults: u8,
    /// Losses of a voter's state per run.
    pub losses: u8,
    /// The voters that join the hold's set start without their state.
    pub joiners_lost: bool,
    /// A planted bug, or none.
    pub mutant: Mutant,
}

impl MoveModel {
    /// A hold used by voter 1 alone, held by candidate 10, with candidate
    /// 11 contending; movers 20 and 21, to `[1, 2, 3]` and `to`; a run of
    /// `horizon` rounds with `faults` faults.
    pub fn new(to: &[WorkerId], horizon: u64, faults: u8) -> Self {
        let mut voters: BTreeSet<WorkerId> = [1, 2, 3].into();
        voters.extend(to.iter().copied());
        Self {
            voters: voters.into_iter().collect(),
            from: vec![1],
            movers: vec![(20, vec![1, 2, 3]), (21, to.to_vec())],
            candidates: vec![10, 11],
            horizon,
            faults,
            losses: 0,
            joiners_lost: false,
            mutant: Mutant::None,
        }
    }

    /// A hold used by voters 1 to 3, which movers 20 and 21 move to all
    /// five and to `to`: a majority of the old set freezes and seals, so
    /// one voter of it may miss either, and either mover may hear of the
    /// other's move from one voter only.
    pub fn of_three(to: &[WorkerId], horizon: u64, faults: u8) -> Self {
        Self {
            voters: (1..=5).collect(),
            from: vec![1, 2, 3],
            movers: vec![(20, (1..=5).collect()), (21, to.to_vec())],
            ..Self::new(to, horizon, faults)
        }
    }

    fn config(&self) -> HoldConfig {
        HoldConfig::new(self.from.iter().copied())
            .map(|c| {
                c.with_scheme(MODEL)
                    .with_step(1)
                    .with_retry(2)
                    .with_resend(1)
                    .with_attempt(3)
            })
            .and_then(|c| c.with_confirm(2, 8))
            .expect("valid hold rounds")
    }

    fn voter_index(&self, id: WorkerId) -> Option<usize> {
        self.voters.iter().position(|&v| v == id)
    }

    fn candidate_index(&self, id: WorkerId) -> Option<usize> {
        self.candidates.iter().position(|&c| c == id)
    }

    fn mover_index(&self, id: WorkerId) -> Option<usize> {
        self.movers.iter().position(|(m, _)| *m == id)
    }

    /// One line about `w`.
    pub fn describe(&self, w: &World) -> String {
        let mut out = format!("r={}", w.round);
        for (v, id) in w.voters.iter().zip(&self.voters) {
            let d = v.durable();
            let up = match v {
                Voter::Up(..) => "",
                Voter::Down(..) => " down",
                Voter::Recovering(_) => " recovering",
            };
            let holder = d.holder.map(|h| h.worker.to_string()).unwrap_or_default();
            let frozen = if v.moving().frozen() { " frozen" } else { "" };
            out += &format!(
                " | v{id}{up} {:?} e{}->{holder}{frozen}",
                v.set(),
                d.highest.epoch
            );
        }
        for (c, id) in w.candidates.iter().zip(&self.candidates) {
            let h = c.candidate.holding().map(|t| t.epoch);
            out += &format!(" | c{id} {:?} holds {h:?}", c.candidate.config().voters());
        }
        for (m, (id, _)) in w.movers.iter().zip(&self.movers) {
            let state = match (&m.mover, m.done) {
                (_, true) => "done".to_string(),
                (Some(m), _) => format!("{:?}->{:?}", m.ballot(), m.to()),
                (None, _) => "idle".to_string(),
            };
            out += &format!(" | m{id} {state}");
        }
        out += &format!(" | faults left {}", w.faults);
        out
    }

    fn holder_node(&self, w: &World, from: WorkerId) -> Option<(usize, u64)> {
        let c = self.candidate_index(from)?;
        Some((c, w.candidates[c].candidate.lifetime().incarnation))
    }

    /// Carries out what candidate `i` asked for.
    fn outputs(&self, w: &mut World, i: usize, out: Vec<Output>) {
        let from = self.candidates[i];
        for o in out {
            match o {
                Output::Request(to, r) => {
                    let set = w.candidates[i].candidate.config().voters().to_vec();
                    w.net.insert(Envelope {
                        from,
                        to,
                        msg: Msg::Request(set, r),
                    });
                }
                Output::Peer(to, m) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Peer(m),
                }),
                Output::Event(HoldEvent::Acquired { token, .. }) => {
                    if *w.epochs.entry(token).or_insert(from) != from {
                        w.shared = true;
                    }
                    if w.candidates[i].candidate.config().voters() != self.from {
                        w.acquired_after_move = true;
                    }
                }
                Output::Event(HoldEvent::Confirmed { .. }) => {
                    if w.candidates[i].candidate.config().voters() != self.from {
                        w.confirmed_after_move = true;
                    }
                }
                Output::Event(HoldEvent::Moving) => w.refused_moving = true,
                Output::Event(_) => {}
            }
        }
    }

    /// Carries out what mover `i` asked for, and what its end says.
    fn mover_outputs(&self, w: &mut World, i: usize, out: Vec<(WorkerId, MoveRequest)>) {
        let (from, _) = &self.movers[i];
        for (to, r) in out {
            w.net.insert(Envelope {
                from: *from,
                to,
                msg: Msg::Move(r),
            });
        }
        let node = &mut w.movers[i];
        let Some(outcome) = node.mover.as_ref().and_then(Mover::outcome) else {
            return;
        };
        match outcome {
            MoveOutcome::Moved { chain } => {
                node.mover = None;
                node.done = true;
                for m in &chain {
                    if m.from == self.from {
                        w.targets.insert(m.to.clone());
                    }
                }
                for to in self.candidates.iter().copied().chain([SINK]) {
                    w.net.insert(Envelope {
                        from: *from,
                        to,
                        msg: Msg::Moved(chain.clone()),
                    });
                }
            }
            MoveOutcome::Refused { promised } => {
                w.outbid = true;
                node.seen = node.seen.max(promised);
                node.mover = None;
            }
            MoveOutcome::GaveUp => node.mover = None,
        }
    }

    fn start_mover(&self, w: &mut World, i: usize, later: bool) {
        let (id, to) = &self.movers[i];
        let node = &mut w.movers[i];
        node.starts -= 1;
        let ballot = Ballot::above(node.seen, *id);
        let config = self.config();
        let (mover, out) = Mover::start(
            config.instance().clone(),
            config.faults(),
            MODEL,
            ballot,
            self.from.clone(),
            to.clone(),
            Vec::new(),
            RESEND,
            ATTEMPT,
        );
        node.mover = Some(mover);
        if later {
            // Started between rounds: its requests go out in the next one,
            // so that the other mover may start before they arrive.
            for (to, r) in out {
                w.net.insert_later(Envelope {
                    from: *id,
                    to,
                    msg: Msg::Move(r),
                });
            }
        } else {
            self.mover_outputs(w, i, out);
        }
    }

    fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(set, request) => self.request(w, from, to, set, request),
            Msg::Reply(reply, life, recorded) => {
                if let Some(c) = self.candidate_index(to) {
                    let candidate = &mut w.candidates[c].candidate;
                    candidate.lifetime_of(from, life, &recorded);
                    let out = candidate.handle(from, reply);
                    self.outputs(w, c, out);
                }
            }
            Msg::Peer(m) => {
                if let Some(c) = self.candidate_index(to) {
                    let out = w.candidates[c].candidate.handle_peer(from, m);
                    self.outputs(w, c, out);
                }
            }
            Msg::Move(request) => self.move_request(w, from, to, &request),
            Msg::Recover(life, asked) => self.recover(w, from, to, life, asked),
            Msg::Recovery(life, asked, answer) => self.recovered(w, from, to, life, &asked, answer),
            Msg::MoveReply(reply, life, recorded) => {
                if let Some(m) = self.mover_index(to)
                    && let Some(mover) = w.movers[m].mover.as_mut()
                {
                    mover.lifetime_of(from, life, &recorded);
                    let out = mover.handle(from, reply);
                    self.mover_outputs(w, m, out);
                }
            }
            Msg::Moved(chain) => {
                if to == SINK {
                    let _ = w.sink.moved(&chain);
                } else if let Some(c) = self.candidate_index(to) {
                    let out = w.candidates[c].candidate.moved(chain);
                    self.outputs(w, c, out);
                }
            }
            Msg::Effect(certificate) => self.effect(w, &certificate),
        }
    }

    /// What voter `v`'s answers name besides: its incarnation and the
    /// recoveries it recorded.
    fn names(w: &World, v: usize) -> (u64, Recorded) {
        let recorded = w.recorded[v].iter().map(|(&w, &i)| (w, i)).collect();
        (w.lives[v], recorded)
    }

    /// Voter `v` comes back without its state, and asks those of the old
    /// set, the one it is told of.
    fn forget(&self, w: &mut World, v: usize) {
        w.lives[v] += 1;
        w.recorded[v].clear();
        let (recovery, ask) = self.recovery(v);
        self.ask(w, v, &recovery, ask);
        w.voters[v] = Voter::Recovering(recovery);
    }

    /// The recovery of voter `v`, told of the old set, and whom it asks.
    fn recovery(&self, v: usize) -> (VoterRecovery, Vec<WorkerId>) {
        let faults = self.config().faults();
        VoterRecovery::start(self.voters[v], self.from.clone(), faults, RESEND)
    }

    fn ask(&self, w: &mut World, v: usize, recovery: &VoterRecovery, ask: Vec<WorkerId>) {
        for to in ask {
            w.net.insert(Envelope {
                from: self.voters[v],
                to,
                msg: Msg::Recover(w.lives[v], recovery.set().to_vec()),
            });
        }
    }

    /// A recovery read at a voter: it records the recovery, and answers.
    fn recover(&self, w: &mut World, from: WorkerId, to: WorkerId, life: u64, asked: Vec<u64>) {
        let Some(v) = self.voter_index(to) else {
            return;
        };
        let Voter::Up(voter, set) = &w.voters[v] else {
            return;
        };
        let (durable, mut moving, set) = (voter.durable(), voter.moving().clone(), set.clone());
        if self.mutant == Mutant::UnreadSeal {
            moving.sealed = None;
        }
        let known = w.recorded[v].entry(from).or_default();
        *known = (*known).max(life);
        let answer = RecoveryAnswer {
            resolved: true,
            durable,
            moving,
            set,
            recorded: Self::names(w, v).1,
        };
        w.net.insert(Envelope {
            from: to,
            to: from,
            msg: Msg::Recovery(life, asked, answer),
        });
    }

    /// The answer to a recovery read.
    fn recovered(
        &self,
        w: &mut World,
        from: WorkerId,
        to: WorkerId,
        life: u64,
        asked: &[WorkerId],
        answer: RecoveryAnswer,
    ) {
        let Some(v) = self.voter_index(to).filter(|&v| w.lives[v] == life) else {
            return;
        };
        let Voter::Recovering(recovery) = &w.voters[v] else {
            return;
        };
        let mut recovery = recovery.clone();
        let ask = recovery.handle(from, asked, answer, &Instance::default(), MODEL);
        let Some(done) = recovery.done() else {
            self.ask(w, v, &recovery, ask);
            w.voters[v] = Voter::Recovering(recovery);
            return;
        };
        for (worker, inc) in done.recorded.into_iter().chain([(to, life)]) {
            let known = w.recorded[v].entry(worker).or_default();
            *known = (*known).max(inc);
        }
        let voter = HoldVoter::from_durable(done.durable).with_moving(done.moving);
        w.voters[v] = Voter::Up(voter, done.set);
        w.resolved.insert(to);
        w.recovered = true;
    }

    /// Whether voter `v` may lose its state: the hold bears one more voter
    /// without state in each set that counts.
    fn bears(&self, w: &World, v: WorkerId) -> bool {
        let faults = self.config().faults();
        let lost = |set: &[WorkerId]| {
            let lost =
                |(voter, id): &(&Voter, &WorkerId)| voter.is_recovering() && set.contains(id);
            w.voters.iter().zip(&self.voters).filter(lost).count()
        };
        let installed = |set: &[WorkerId]| {
            let on = |(voter, id): &(&Voter, &WorkerId)| voter.set() == set && set.contains(id);
            w.voters.iter().zip(&self.voters).filter(on).count() >= faults.quorum(set.len())
        };
        let moved = w.targets.iter().find(|set| installed(set));
        let sets: Vec<&Vec<WorkerId>> = match moved {
            Some(set) => vec![set],
            None => self
                .movers
                .iter()
                .map(|(_, to)| to)
                .chain([&self.from])
                .collect(),
        };
        sets.iter()
            .filter(|set| set.contains(&v))
            .all(|set| lost(set) < set.len() - faults.quorum(set.len()))
    }

    /// A candidate's request at a voter, through the pin check.
    fn request(
        &self,
        w: &mut World,
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        request: HoldRequest,
    ) {
        let (Some(v), Some((c, incarnation))) = (self.voter_index(to), self.holder_node(w, from))
        else {
            return;
        };
        let (life, recorded) = Self::names(w, v);
        if w.voters[v].is_recovering() {
            let reply = recovering(&request);
            let signed = SignedReply::sign(reply, from, &Instance::default(), 0, &ModelKey(to));
            w.net.insert(Envelope {
                from: to,
                to: from,
                msg: Msg::Reply(signed, life, recorded),
            });
            return;
        }
        let Voter::Up(voter, pinned) = &mut w.voters[v] else {
            return;
        };
        if *pinned != set {
            // A set that moved to the voter's: it names the moves.
            let moves = &voter.moving().moves;
            if let Some(i) = moves.iter().position(|m| m.from == set) {
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Moved(moves[i..].to_vec()),
                });
                return;
            }
            // A voter behind the candidate's moves takes them.
            let known = w.candidates[c].candidate.moves();
            if known.iter().any(|m| m.from == *pinned) {
                w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Move(MoveRequest::Install {
                        chain: known.to_vec(),
                    }),
                });
            }
            return;
        }
        voter.lifetime(from, incarnation);
        let frozen = voter.moving().frozen();
        let reply = if frozen && self.mutant == Mutant::FrozenVoter {
            // A voter that ignores its promise.
            let mut thawed = voter.clone();
            thawed.stored_moving(MoveDurable {
                promised: Ballot::default(),
                ..voter.moving().clone()
            });
            let reply = answer(Mutant::None, &mut thawed, from, &request);
            voter.stored(thawed.durable());
            reply
        } else {
            answer(Mutant::None, voter, from, &request)
        };
        if frozen && matches!(reply, HoldReply::Granted { .. }) {
            w.frozen_voted = true;
        }
        let signed = SignedReply::sign(reply, from, &Instance::default(), 0, &ModelKey(to));
        w.net.insert(Envelope {
            from: to,
            to: from,
            msg: Msg::Reply(signed, life, recorded),
        });
    }

    /// A move request at a voter.
    fn move_request(&self, w: &mut World, from: WorkerId, to: WorkerId, request: &MoveRequest) {
        let Some(v) = self.voter_index(to) else {
            return;
        };
        let (life, recorded) = Self::names(w, v);
        if w.voters[v].is_recovering()
            && self.mutant == Mutant::UnreadyMove
            && matches!(request, MoveRequest::Look { .. })
        {
            w.net.insert(Envelope {
                from: to,
                to: from,
                msg: Msg::MoveReply(MoveReply::Ready, life, recorded),
            });
            return;
        }
        let resolved = w.resolved.clone();
        let Voter::Up(voter, set) = &mut w.voters[v] else {
            return;
        };
        let key = ModelKey(to);
        let config = self.config();
        let cx = MoveContext {
            me: to,
            instance: config.instance(),
            faults: config.faults(),
            scheme: MODEL,
            trust: 0,
            signer: &key,
        };
        let before = voter.durable();
        let was_frozen = voter.moving().frozen();
        let (reply, pin) = voter.handle_move(set, request, &cx);
        if voter.moving().frozen() && !was_frozen && self.from.contains(&to) {
            w.frozen_both.insert(to);
            let ready = |set: &[WorkerId]| {
                let can = set.iter().filter(|v| resolved.contains(v)).count();
                can >= config.faults().quorum(set.len())
            };
            w.frozen_unready |= self
                .mover_index(from)
                .is_some_and(|m| !ready(&self.movers[m].1));
        }
        if let Some(pin) = pin {
            if self.mutant == Mutant::MoveWithoutFloor && !self.from.contains(&to) {
                // An install that leaves the new voter's epochs as they
                // were.
                voter.stored(before);
            }
            if pin != *set {
                w.moved = true;
                if w.frozen_both.contains(&to) && pin.contains(&to) {
                    w.frozen_then_installed = true;
                }
            }
            *set = pin;
        }
        for m in &voter.moving().moves {
            if m.from == self.from {
                w.targets.insert(m.to.clone());
            }
        }
        if self.mover_index(from).is_some() {
            w.net.insert(Envelope {
                from: to,
                to: from,
                msg: Msg::MoveReply(reply, life, recorded),
            });
        }
    }

    /// An effect at the sink.
    fn effect(&self, w: &mut World, certificate: &Certificate) {
        let (token, holder) = (certificate.token, certificate.holder);
        let before = w.sink.newest();
        let followed = w.sink.set();
        let signed_by: Vec<WorkerId> = certificate
            .votes
            .iter()
            .map(|s| crate::owner(&s.key))
            .collect();
        let new_set = !signed_by.iter().all(|v| self.from.contains(v));
        let tag = holder.worker * 1000 + holder.incarnation;
        // One effect per tenure and set signed by.
        let id = tag * 10 + u64::from(new_set);
        // An epoch it took for this holder already needs no certificate
        // again.
        let known = w.sink_took.get(&token) == Some(&tag);
        match w.sink.accept(token, certificate, id) {
            Ok(()) => {
                if before.is_some_and(|b| token < b) {
                    w.sink_regressed = true;
                }
                if *w.sink_took.entry(token).or_insert(tag) != tag {
                    w.sink_split = true;
                }
                if new_set && !known {
                    // It followed the moves to the set that signed, before
                    // or with this certificate.
                    let now = w.sink.set();
                    if !signed_by.iter().all(|v| now.contains(v)) {
                        w.sink_unmoved = true;
                    }
                    if w.sink_refused_new {
                        w.sink_took_new_after_refusal = true;
                    }
                }
            }
            Err(FenceRefusal::Uncertified(_))
                if new_set && certificate.moves.is_empty() && followed == self.from =>
            {
                w.sink_refused_new = true;
            }
            Err(_) => {}
        }
    }

    fn new_round(&self, w: &mut World) {
        w.round += 1;
        w.net.new_round();
        for c in &mut w.candidates {
            c.ticked = false;
        }
        for m in &mut w.movers {
            m.ticked = false;
        }
        for v in 0..w.voters.len() {
            if let Voter::Recovering(recovery) = &w.voters[v]
                && !w.asleep.contains(&self.voters[v])
            {
                let mut recovery = recovery.clone();
                let ask = recovery.tick();
                self.ask(w, v, &recovery, ask);
                w.voters[v] = Voter::Recovering(recovery);
            }
        }
    }

    /// The first candidate acquires the hold on the old set, with nothing
    /// lost.
    fn prelude(&self, w: &mut World) {
        for _ in 0..8 {
            if w.candidates[0].candidate.holding().is_some() {
                break;
            }
            let out = w.candidates[0].candidate.tick();
            self.outputs(w, 0, out);
            while let Some(e) = w.net.next().cloned() {
                w.net.remove(&e);
                self.deliver(w, e);
            }
        }
        assert!(
            w.candidates[0].candidate.holding().is_some(),
            "the first candidate holds"
        );
    }
}

impl Model for MoveModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let config = self.config();
        let keys = self.from.iter().map(|&v| ModelKey(v).public());
        let mut w = World {
            round: 0,
            voters: self
                .voters
                .iter()
                .map(|_| Voter::Up(HoldVoter::new(), self.from.clone()))
                .collect(),
            lives: vec![1; self.voters.len()],
            recorded: vec![BTreeMap::new(); self.voters.len()],
            resolved: BTreeSet::new(),
            candidates: self
                .candidates
                .iter()
                .enumerate()
                .map(|(rank, &id)| CandidateNode {
                    candidate: HoldCandidate::new(
                        id,
                        1,
                        config.clone(),
                        u32::try_from(rank).expect("few candidates"),
                    ),
                    ticked: false,
                    acted: BTreeSet::new(),
                })
                .collect(),
            movers: self
                .movers
                .iter()
                .map(|_| MoverNode {
                    mover: None,
                    ticked: false,
                    starts: 2,
                    seen: Ballot::default(),
                    done: false,
                })
                .collect(),
            net: Net::default(),
            sink: Fence::with_scheme(VoterSet::new(Instance::default(), keys), MODEL),
            faults: self.faults,
            losses: self.losses,
            asleep: BTreeSet::new(),
            crashed: false,
            released: false,
            epochs: BTreeMap::new(),
            shared: false,
            frozen_voted: false,
            frozen_unready: false,
            recovered: false,
            targets: BTreeSet::new(),
            sink_regressed: false,
            sink_split: false,
            sink_unmoved: false,
            sink_took: BTreeMap::new(),
            moved: false,
            frozen_both: BTreeSet::new(),
            frozen_then_installed: false,
            outbid: false,
            refused_moving: false,
            confirmed_after_move: false,
            acquired_after_move: false,
            sink_refused_new: false,
            sink_took_new_after_refusal: false,
        };
        self.prelude(&mut w);
        for (v, id) in self.voters.iter().enumerate() {
            if self.joiners_lost && !self.from.contains(id) {
                w.voters[v] = Voter::Recovering(self.recovery(v).0);
                w.asleep.insert(*id);
            } else {
                w.resolved.insert(*id);
            }
        }
        vec![w]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        let faulty = w.faults > 0;
        if let Some(e) = w.net.next() {
            actions.push(Action::Deliver(e.clone()));
            if faulty {
                actions.push(Action::Postpone(e.clone()));
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
            }
            return;
        }
        if let Some(c) = w.candidates.iter().position(|c| !c.ticked) {
            actions.push(Action::Tick(self.candidates[c]));
            return;
        }
        if let Some(m) = w.movers.iter().position(|m| !m.ticked) {
            actions.push(Action::TickMover(self.movers[m].0));
            return;
        }
        // Between rounds.
        if w.round >= self.horizon {
            return;
        }
        // An effect per tenure and set, with the moves and without them.
        for (c, &id) in w.candidates.iter().zip(&self.candidates) {
            let Some(t) = c.candidate.holding() else {
                continue;
            };
            let set = c.candidate.config().voters().to_vec();
            for with_moves in [true, false] {
                if !c.acted.contains(&(t, set.clone(), with_moves)) {
                    actions.push(Action::Act(id, with_moves));
                }
            }
            if !actions.is_empty() {
                return;
            }
            if !w.released {
                actions.push(Action::Release(id));
            }
        }
        actions.push(Action::Round);
        for (m, (id, _)) in w.movers.iter().zip(&self.movers) {
            if m.mover.is_none() && !m.done && m.starts == 2 {
                actions.push(Action::Start(*id));
            }
        }
        if !w.asleep.is_empty() {
            actions.push(Action::Wake);
        }
        let crash = w.faults > 0 && !w.crashed;
        for (v, &id) in w.voters.iter().zip(&self.voters) {
            match v {
                Voter::Up(..) if crash => actions.push(Action::Crash(id)),
                Voter::Up(..) | Voter::Recovering(_) => {}
                Voter::Down(..) => actions.push(Action::Restart(id)),
            }
            if w.losses > 0 && matches!(v, Voter::Up(..)) && self.bears(w, id) {
                actions.push(Action::Forget(id));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Round => self.new_round(&mut w),
            Action::Deliver(e) => {
                w.net.remove(&e);
                self.deliver(&mut w, e);
            }
            Action::Postpone(e) => {
                w.faults -= 1;
                w.net.postpone(&e);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.net.remove(&e);
            }
            Action::Tick(id) => {
                let c = self.candidate_index(id)?;
                w.candidates[c].ticked = true;
                let out = w.candidates[c].candidate.tick();
                self.outputs(&mut w, c, out);
            }
            Action::TickMover(id) => {
                let m = self.mover_index(id)?;
                w.movers[m].ticked = true;
                let node = &mut w.movers[m];
                if let Some(mover) = node.mover.as_mut() {
                    let out = mover.tick();
                    self.mover_outputs(&mut w, m, out);
                } else if !node.done && node.starts == 1 {
                    // Refused or given up: once more, above what it saw.
                    self.start_mover(&mut w, m, false);
                }
            }
            Action::Start(id) => {
                let m = self.mover_index(id)?;
                self.start_mover(&mut w, m, true);
            }
            Action::Act(id, with_moves) => {
                let c = self.candidate_index(id)?;
                let node = &mut w.candidates[c];
                let token = node.candidate.holding()?;
                let mut certificate = node.candidate.certificate()?.clone();
                node.acted
                    .insert((token, node.candidate.config().voters().to_vec(), with_moves));
                if !with_moves {
                    certificate.moves.clear();
                }
                w.net.insert(Envelope {
                    from: id,
                    to: SINK,
                    msg: Msg::Effect(certificate),
                });
            }
            Action::Release(id) => {
                w.released = true;
                let c = self.candidate_index(id)?;
                let out = w.candidates[c].candidate.release();
                self.outputs(&mut w, c, out);
            }
            Action::Crash(id) => {
                w.faults -= 1;
                w.crashed = true;
                let v = self.voter_index(id)?;
                let Voter::Up(voter, set) = &w.voters[v] else {
                    return None;
                };
                w.voters[v] = Voter::Down(voter.durable(), voter.moving().clone(), set.clone());
            }
            Action::Forget(id) => {
                w.losses -= 1;
                let v = self.voter_index(id)?;
                self.forget(&mut w, v);
            }
            Action::Wake => {
                for id in std::mem::take(&mut w.asleep) {
                    let v = self.voter_index(id)?;
                    let (recovery, ask) = self.recovery(v);
                    self.ask(&mut w, v, &recovery, ask);
                }
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                let Voter::Down(d, m, set) = &w.voters[v] else {
                    return None;
                };
                w.voters[v] = Voter::Up(
                    HoldVoter::from_durable(*d).with_moving(m.clone()),
                    set.clone(),
                );
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("each epoch has one holder", |_, w: &World| !w.shared),
            Property::always("a frozen voter votes on nothing", |_, w: &World| {
                !w.frozen_voted
            }),
            Property::always("a set moves to one set", |_, w: &World| {
                w.targets.len() <= 1
            }),
            Property::always("a set freezes for one that can vote", |_, w: &World| {
                !w.frozen_unready
            }),
            Property::always("the sink never takes an older epoch", |_, w: &World| {
                !w.sink_regressed
            }),
            Property::always("the sink takes one holder per epoch", |_, w: &World| {
                !w.sink_split
            }),
            Property::always(
                "the sink takes a new set's certificate only after the moves",
                |_, w: &World| !w.sink_unmoved,
            ),
            Property::sometimes("the hold moved", |_, w: &World| w.moved),
            Property::sometimes("a voter recovered", |_, w: &World| w.recovered),
            Property::sometimes(
                "a voter frozen on the old set is installed on the new one",
                |_, w: &World| w.frozen_then_installed,
            ),
            Property::sometimes("a mover is outbid", |_, w: &World| w.outbid),
            Property::sometimes("a confirm is refused with Moving", |_, w: &World| {
                w.refused_moving
            }),
            Property::sometimes("the holder confirms on the new set", |_, w: &World| {
                w.confirmed_after_move
            }),
            Property::sometimes("a new epoch on the new set", |_, w: &World| {
                w.acquired_after_move
            }),
            Property::sometimes(
                "the sink refuses a new set's certificate, then takes one",
                |_, w: &World| w.sink_took_new_after_refusal,
            ),
        ]
    }
}
