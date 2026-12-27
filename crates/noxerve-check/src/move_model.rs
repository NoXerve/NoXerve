//! A Stateright model of a move of a hold's voter set, over the real
//! [`HoldVoter`], [`HoldCandidate`], [`Mover`] and [`Fence`].
//!
//! # What is modelled
//!
//! - **Voters.** Every voter starts pinned to the old set `V`, as the
//!   voters of workers that joined later are once they have caught up. Or
//!   those that join ([`MoveModel::newcomers`]) are pinned to nothing at
//!   first, and catch up at any time: each then learns the newest set that
//!   a voter which is up names, by its name alone. It is pinned to a first
//!   set, and **awaits** the moves to a set that a move made: it asks the
//!   voters of that set, and of the one before it, for them in every round,
//!   and votes on nothing until it has them.
//!   A candidate's request reaches a voter's [`HoldVoter`] only if both use
//!   one set, as the runtime library's pin check lets it. A voter pinned to
//!   a set that the request's set moved to names the moves to the
//!   candidate; a voter pinned to an older set of the candidate's moves is
//!   sent them by the candidate, as an install.
//! - **Candidates.** Each is the real [`HoldCandidate`] over `V`. The first
//!   holds the hold at the start, under a certificate of `V`; the other
//!   contends. A candidate learns the moves from a voter or from a mover
//!   that ended, and follows them ([`HoldCandidate::moved`]). It may start
//!   again ([`MoveModel::restarts`]): in a new incarnation, it knows the
//!   moves it had learned, which its worker keeps, and else catches up and
//!   awaits moves as a voter does.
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
//! - always: each epoch is acquired by one lifetime at most;
//! - always: a lifetime that holds keeps its epoch, until it releases it or
//!   gives way, unless no quorum confirmed it for long: no voter counts it
//!   as over, since none does in this model while it runs;
//! - always: no voter signs votes for two lifetimes in one epoch within
//!   one incarnation, which would prove that it lied. A voter that lost
//!   its state may sign again in an epoch whose only vote it forgot: no
//!   quorum took that vote, as a recovery reads a voter of every quorum,
//!   so it made no holder, and votes of two incarnations prove nothing
//!   unless a certificate counts the earlier (next law);
//! - always: a voter whose vote is counted in a certificate signs no vote
//!   for another lifetime in that epoch in a later incarnation: the two
//!   are a proof that it lied. A recovery reads a voter of every quorum,
//!   and a move carries the epochs a quorum granted in its floor, so it
//!   signs again only in an epoch whose vote no certificate counts. The
//!   vote it signs again may be counted itself: that proves nothing against
//!   the one it forgot, which decided nothing. Certificates for one
//!   lifetime are left out: a holder renews its certificate from confirm
//!   votes, so after a voter recovered one epoch's certificate may carry
//!   its vote of the first incarnation and later one of the next;
//! - always: a holder on a set that a move made has the moves to show;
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
//!
//! [`MoveModel::settles`] checks progress: from a state, with no more
//! faults, every voter up and one candidate that wants the hold, that one
//! gets it, and the sink takes its effects.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    Ballot, Certificate, Fence, FenceRefusal, HoldCandidate, HoldConfig, HoldEvent, HoldReply,
    HoldRequest, HoldVoter, Holder, Instance, MoveCertificate, MoveContext, MoveDurable,
    MoveOutcome, MoveReply, MoveRequest, Mover, Output, PeerMessage, RecoveryAnswer, RoundId,
    SignedReply, StopReason, VoterDurable, VoterKey, VoterRecovery, VoterSet, Wish,
};
use stateright::{Model, Property};

use crate::{MODEL, ModelKey, Mutant, answer};

mod due;
mod frozen;
mod installs;
mod links;
mod losses;
mod names;
mod search;
mod settle;
mod sink;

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
    /// From a candidate to a voter: it withdraws its requests up to this
    /// round.
    Withdraw(RoundId),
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
    /// It caught up, and knows by name alone a set that a move made, and
    /// the set that one grew from.
    Awaiting {
        voter: HoldVoter,
        set: Vec<WorkerId>,
        from: Vec<WorkerId>,
    },
}

impl Voter {
    fn set(&self) -> &[WorkerId] {
        match self {
            Self::Up(_, s) | Self::Down(_, _, s) => s,
            Self::Recovering(_) | Self::Awaiting { .. } => &[],
        }
    }

    fn moving(&self) -> &MoveDurable {
        match self {
            Self::Up(v, _) => v.moving(),
            Self::Down(_, m, _) => m,
            Self::Recovering(_) | Self::Awaiting { .. } => &NOTHING,
        }
    }

    fn durable(&self) -> VoterDurable {
        match self {
            Self::Up(v, _) => v.durable(),
            Self::Down(d, _, _) => d.clone(),
            Self::Recovering(_) | Self::Awaiting { .. } => VoterDurable::default(),
        }
    }

    fn is_recovering(&self) -> bool {
        matches!(self, Self::Recovering(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateNode {
    candidate: HoldCandidate,
    /// It started again, and knows by name alone a set that a move made,
    /// and the set that one grew from: it asks for the moves, and for
    /// nothing else.
    awaits: Option<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// It has taken its round in this model round.
    ticked: bool,
    /// The epochs and sets it sent an effect under, with its
    /// certificate's moves or without them.
    acted: BTreeSet<(Stamp, Vec<WorkerId>, bool)>,
    /// The voters it installed as they put its request aside, with the
    /// number of moves sent and whether each counted as back since.
    installs: BTreeMap<WorkerId, (usize, bool)>,
    /// The move of its own worker (`frozen`).
    own: frozen::OwnMove,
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
    restarts: u8,
    released: bool,
    /// The voters that have not caught up yet.
    newcomers: BTreeSet<WorkerId>,
    /// Pairs of workers cut off from each other, the smaller first
    /// (`links`).
    cut: BTreeSet<(WorkerId, WorkerId)>,
    /// By voter and candidate, the request that the voter keeps, and
    /// whether it refused it already as `recovering` (`links`).
    kept: BTreeMap<(WorkerId, WorkerId), (Vec<WorkerId>, HoldRequest, bool)>,
    /// The lifetime that acquired each epoch.
    pub epochs: BTreeMap<Stamp, Holder>,
    /// Two lifetimes acquired one epoch.
    pub shared: bool,
    /// The epoch of a holder that ran was declared over.
    pub ousted: bool,
    /// A holder on a set that a move made had no moves to show.
    pub bare: bool,
    /// Whom each voter signed a vote for, by the incarnation the vote
    /// names and epoch.
    signed: BTreeMap<(WorkerId, u64, Stamp), Holder>,
    /// A voter signed votes for two lifetimes in one epoch, in one
    /// incarnation.
    pub lied: bool,
    /// For each epoch and voter key, the lifetime and the voter's
    /// incarnation of a vote in a certificate that a holder acquired or
    /// showed.
    counted: BTreeMap<(Stamp, VoterKey), BTreeSet<(Holder, u64)>>,
    /// A voter whose vote a certificate counts signed one for another
    /// lifetime in that epoch, in a later incarnation.
    pub against_counted: bool,
    /// A voter or a candidate that awaited moves got them.
    pub heard: bool,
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
    /// A voter that joins catches up.
    CatchUp(WorkerId),
    /// A candidate starts again.
    Again(WorkerId),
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
    /// They are pinned to nothing at first, and catch up at any time.
    pub newcomers: bool,
    /// Restarts of a candidate per run.
    pub restarts: u8,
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
            newcomers: false,
            restarts: 0,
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
        Self::config_on(&self.from)
    }

    /// A candidate's configuration with the voters `set`.
    fn config_on(set: &[WorkerId]) -> HoldConfig {
        HoldConfig::new(set.iter().copied())
            .map(|c| c.with_scheme(MODEL))
            .expect("voters")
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
                Voter::Awaiting { .. } => " awaiting",
            };
            let holder = d.holder.map(|h| h.worker.to_string()).unwrap_or_default();
            let frozen = if v.moving().frozen() { " frozen" } else { "" };
            let released = if d.released { " released" } else { "" };
            let open = d.open_tenures();
            let open: String = open
                .iter()
                .map(|t| format!(" ({}->{})", t.token.epoch, t.holder.worker))
                .collect();
            out += &format!(
                " | v{id}{up} {:?} e{}->{holder}{released}{open}{frozen}",
                v.set(),
                d.highest.epoch
            );
        }
        for (c, id) in w.candidates.iter().zip(&self.candidates) {
            let h = c.candidate.holding().map(|t| t.epoch);
            let awaits = if c.awaits.is_some() { " awaiting" } else { "" };
            let set = c.candidate.config().voters();
            out += &format!(" | c{id}{awaits} {set:?} holds {h:?}");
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
                    let me = w.candidates[i].candidate.lifetime();
                    if *w.epochs.entry(token).or_insert(me) != me {
                        w.shared = true;
                    }
                    if let Some(c) = w.candidates[i].candidate.certificate().cloned() {
                        Self::count(w, &c);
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
                Output::Event(HoldEvent::Moving) => {
                    w.refused_moving = true;
                    Self::heard_moving(w, i);
                }
                Output::Event(HoldEvent::Stopped {
                    reason: StopReason::Superseded | StopReason::Behind,
                    ..
                }) => w.ousted = true,
                Output::Event(_) => {}
                Output::Withdraw(to, round) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Withdraw(round),
                }),
            }
        }
        let c = &w.candidates[i].candidate;
        if let Some(held) = c.certificate() {
            let set = c.config().voters();
            let shows = held.moves.last().is_some_and(|m| m.to == set);
            w.bare |= set != self.from && !shows;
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
        // As a worker counts its moves: no two of its movers share a ballot.
        node.seen = ballot;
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
        // Over a cut, a request finds no way (`not_now`); the rest is lost.
        if Self::is_cut(w, from, to) && !matches!(msg, Msg::Request(..)) {
            return;
        }
        match msg {
            Msg::Request(set, request) => self.request(w, from, to, set, request),
            Msg::Withdraw(round) => self.withdrawn(w, to, from, round),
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
            Msg::Move(request) => {
                self.move_request(w, from, to, &request);
                // An install may give a voter that had none its set.
                if let Some(v) = self.voter_index(to) {
                    self.answer_kept(w, v);
                }
            }
            Msg::Recover(life, asked) => self.recover(w, from, to, life, asked),
            Msg::Recovery(life, asked, answer) => self.recovered(w, from, to, life, &asked, answer),
            Msg::MoveReply(reply, life, recorded)
                if let Some(c) = self.candidate_index(to)
                    && w.candidates[c].own.mover.is_some() =>
            {
                self.own_move_reply(w, (c, from), reply, life, &recorded);
            }
            Msg::MoveReply(MoveReply::Moved { chain }, ..) if self.mover_index(to).is_none() => {
                self.told(w, from, to, chain);
            }
            Msg::MoveReply(reply, life, recorded) => {
                if reply == MoveReply::Installed
                    && let Some(c) = self.candidate_index(to)
                {
                    self.installed(w, c, from);
                }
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
                    self.follow(w, c, from, chain);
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
        if self.not_now(w, (from, to), &set, &request) {
            return;
        }
        let Voter::Up(voter, pinned) = &mut w.voters[v] else {
            return;
        };
        if *pinned != set {
            // A set that a move made is named with its moves: the
            // candidate follows them, or has more of them and installs the
            // voter.
            let moves = voter.moving().moves.clone();
            if !moves.is_empty() {
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Moved(moves),
                });
                return;
            }
            // One on the first set, or on none, is installed as well.
            let behind = pinned.is_empty() || *pinned == self.from;
            let chain = w.candidates[c].candidate.moves().to_vec();
            if behind && !chain.is_empty() {
                self.install_behind(w, c, to, chain);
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
            let reply = answer(Mutant::None, &mut thawed, from, 0, &request, false);
            voter.stored(thawed.durable());
            reply
        } else {
            let (moves, config) = (&voter.moving().moves, self.config());
            let at = config.instance();
            let proven = request.proves(from, at, pinned, moves, config.faults(), MODEL);
            answer(Mutant::None, voter, from, 0, &request, proven)
        };
        if frozen && matches!(reply, HoldReply::Granted { .. }) {
            w.frozen_voted = true;
        }
        let signs = match self.mutant {
            Mutant::UnsignedIncarnation => 1,
            _ => life,
        };
        let signed = SignedReply::sign(reply, from, &Instance::default(), 0, signs, &ModelKey(to));
        if let HoldReply::Granted { token, holder, .. } = reply {
            Self::signed(w, to, signed.incarnation, token, holder);
        }
        w.net.insert(Envelope {
            from: to,
            to: from,
            msg: Msg::Reply(signed, life, recorded),
        });
        Self::due(w, v, to);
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
        // One that awaits the moves can say that it will vote, and takes an
        // install; it has nothing to promise, seal or name.
        if let Voter::Awaiting { voter, .. } = &w.voters[v]
            && match request {
                MoveRequest::Look { .. } => true,
                MoveRequest::Install { chain } => !chain.is_empty(),
                _ => false,
            }
        {
            let up = Voter::Up(voter.clone(), Vec::new());
            let awaiting = std::mem::replace(&mut w.voters[v], up);
            self.move_request(w, from, to, request);
            match w.voters[v].set().is_empty() {
                true => w.voters[v] = awaiting,
                false => {
                    w.heard = true;
                    self.answer_kept(w, v);
                }
            }
            return;
        }
        let Voter::Up(voter, set) = &mut w.voters[v] else {
            return;
        };
        let asks = matches!(request, MoveRequest::Install { chain } if chain.is_empty());
        if asks && set.is_empty() {
            return;
        }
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
            } else if self.mutant == Mutant::OneCarried && voter.durable().open.len() > 1 {
                let mut one = voter.durable();
                one.open.clear();
                voter.stored(one);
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
        // Every move request is answered, as the runtime's voters do: a
        // candidate hears from the voters it installs, and its worker's own
        // mover from those it asks (`frozen`).
        w.net.insert(Envelope {
            from: to,
            to: from,
            msg: Msg::MoveReply(reply, life, recorded),
        });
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
        self.tick_recoveries(w);
        self.ask_for_moves(w);
    }

    /// The first candidate acquires the hold on the old set, with nothing
    /// lost.
    fn prelude(&self, w: &mut World) {
        for _ in 0..8 {
            if w.candidates[0].candidate.holding().is_some() {
                break;
            }
            // Its program wants the hold: it takes a heartbeat and goes on.
            let c = &mut w.candidates[0].candidate;
            c.set_wish(Wish::Hold);
            let mut out = c.heartbeat();
            out.extend(c.resume());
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
