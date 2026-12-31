//! A Stateright model of the hold over the real [`HoldVoter`] and
//! [`HoldCandidate`].
//!
//! # What is modelled
//!
//! - **Actors.** Each voter and candidate is the real state machine. A
//!   voter answers requests through [`answer`] and signs its answer; a
//!   candidate takes signed replies, peer messages and its own rounds. The
//!   holder's effects carry its certificate to a real [`Fence`], which
//!   pinned the voters' keys.
//! - **Liar.** One voter may equivocate ([`HoldModel::liar`]): it answers
//!   through [`lie`], signing a grant for whoever asks.
//! - **Forger.** A process outside the hold may send the sink one effect
//!   under an epoch nobody granted, with a certificate it made up
//!   ([`HoldModel::forge`]).
//! - **Rounds.** The model advances in rounds. In each round, the messages
//!   in flight are handled one at a time in the order they were sent
//!   ([`Flight`]), then every candidate takes membership's heartbeat
//!   ([`HoldCandidate::heartbeat`]) and is told to go on
//!   ([`HoldCandidate::resume`]), in order. No member sees the model's round
//!   count, and none counts rounds.
//! - **Waits.** A voter keeps a pre-vote it refused because another holds,
//!   and answers it later ([`HoldVoter::due`]) after anything that changed
//!   it: a request, a withdrawal, a verdict, a closed link. Those answers
//!   travel as any other.
//! - **Network.** Each message, when its turn comes, is delivered, or
//!   postponed to a later round, or lost, or delivered with a copy left in
//!   flight. Postponing delays and so reorders messages. A message lost
//!   closes its link, and both ends hear of it; so does a crash.
//! - **Peer links.** A message between candidates rides one link per
//!   pair, as a direct link of the runtime does: in order, once, or lost.
//!   It is never postponed past a later one of its link, nor copied, and a
//!   second message like one in flight rides behind it. There is one way
//!   per pair: no reordering between a direct link and a relay, which the
//!   waits model covers with its ways. A `back` lost is a claim not made,
//!   and its sender hears so ([`HoldCandidate::back_lost`]). A crash loses
//!   every peer message in flight to or from the member that crashed, as
//!   its peer links close with it; its requests, replies and withdrawals in
//!   flight stay, and may come late.
//! - **Pace.** A candidate's round stalls: it skips it, so that candidates
//!   run at different paces, and messages take any number of a member's
//!   rounds to arrive.
//! - **Membership.** A voter learns a candidate's current incarnation from
//!   every message it gets from it, as from the link's handshake. Wrong
//!   verdicts are faults: a voter told that a live holder of record is dead
//!   (an accusation), and a holder told that it is suspected.
//! - **Views that disagree.** With [`HoldModel::split`], the first two
//!   candidates start with a view that ranks them in the order opposite to
//!   the voters' (they agree with each other, and no ties are explored),
//!   until
//!   membership's view change (the `View` action), which comes before
//!   calm: each takes its true rank, and tells the members named in its
//!   attempt that now rank after it, as the runtime does
//!   ([`HoldCandidate::tell_rank`]). The voters' order never changes.
//! - **Changes of wish.** With [`HoldModel::wishes`], a member that does
//!   not hold may give the hold up before calm, and want it again, that
//!   many times in all: giving up, it abandons what it asks for
//!   ([`HoldCandidate::abandon`]), as the runtime does, and again at each
//!   of its rounds while it wants the hold no more, as the runtime's
//!   rounds do; one that starts again takes its program's wish at once;
//!   wanting again, it resumes ([`HoldCandidate::resume`]). Otherwise
//!   every member wants the hold throughout. Once calm, a candidate holds
//!   if one that wants the hold is not behind the newest state version
//!   written: one behind waits for its state to catch up, which the hold
//!   does not bring.
//! - **Allowance.** With [`HoldModel::allowance`], the messages handled
//!   in each round are counted against the allowance of protocol section
//!   7.5 (attempts per event): `(1 + e) × c × a` with `e` the events of the
//!   round, `c` the candidates and `a` the messages of one attempt
//!   ([`per_attempt`]). Each action but a delivery is an event: a
//!   candidate's round, a fault, a change of wish or view, a handover, a
//!   write; calm is one more for each candidate and voter that it brings
//!   back in reach.
//! - **Rounds without end.** In every world, a round that handles more
//!   messages than the allowance of every event of the run so far,
//!   `(1 + E) × c × a`, ends the run as a flood. The bound held in every
//!   run explored. A round that never ends breaks it, and shows as a
//!   counterexample where a search would otherwise follow it for ever.
//!   It cannot see a livelock that spans rounds, which the `leads_to`
//!   properties cover after calm. The allowance above is stricter, round
//!   by round, and holds only in the worlds it is checked in.
//! - **Crashes.** Between rounds, a voter can crash, keeping only its
//!   [`VoterDurable`], and come back through [`HoldVoter::from_durable`]; a
//!   candidate can crash and start again at once in a new incarnation.
//!   With [`HoldModel::amnesia`], a crashed voter may instead come back
//!   without its state, as a worker whose disk was lost, in a new
//!   incarnation: it answers no request while it recovers
//!   ([`VoterRecovery`]), as the runtime's voter does, and decides the
//!   newest of each candidate once it has, but refuses with `recovering`
//!   while its recovery waits only for voters that are down, which it
//!   cannot come to vote past; the other voters record the
//!   recovery and name it in every reply from then on; each candidate
//!   takes in the voter's incarnation and those recoveries before the
//!   reply ([`HoldCandidate::lifetime_of`]).
//! - **Faults.** Every loss, postponement, duplicate, stall, wrong verdict
//!   and crash counts against one budget, [`HoldModel::faults`]: the model
//!   explores every placement of up to that many faults, of any kind, at
//!   any point (at most one of them a crash). Without faults, a run has one
//!   schedule.
//!
//! # What a search covers
//!
//! Every schedule that up to [`HoldModel::faults`] faults make of the order
//! of sending. Each message is handled in its turn, or postponed to the
//! next round, where it keeps its place, or lost or copied, at any of its
//! turns, with each placement of the other faults among them. The order of
//! sending follows from the members' outputs and the model's steps alone,
//! so a change in a message's encoding that changes no member's outputs
//! changes no schedule the search covers (see [`crate::flight`]).
//!
//! A postponement moves a message past the round's ticks, heartbeats and
//! resumes, to the next round. So a message overtakes another only across
//! a round, and only by a fault; within a round the messages are handled
//! in one order, the order of sending, at any budget, as the order of a
//! hash of each message was one order too. Orders inside a round that
//! differ from it are not explored. A schedule in which `k` messages come
//! a round after others sent later spends `k` postponements of the budget.
//! - **Calm.** Faults are allowed until some round, at the latest
//!   [`HoldModel::calm_by`]; the `Calm` action ends them. Crashed voters
//!   come back, every voter learns the truth about every candidate (alive,
//!   in its current incarnation), and from then on nothing is lost,
//!   postponed, duplicated, stalled, crashed or wrongly judged: every
//!   message is handled within its round.
//!
//! A holder sends one effect to the sink, between rounds, early in each
//! tenure.
//!
//! # Shares
//!
//! A search too large for one runner's memory goes in shares
//! ([`HoldModel::share`]), each the runs whose second fault is of its
//! class and every run with fewer than two faults. Together they search
//! what the whole would, and a share finds nothing the whole would not
//! (see the module `share`).
//!
//! # Properties
//!
//! - always, unless a voter lies: each epoch is acquired by one candidate
//!   at most;
//! - always, unless a voter lies: a tenure's epoch is newer than that of
//!   every tenure that began before its holder started the attempt;
//! - always: two certificates for one epoch with different holders hold a
//!   proof against a liar, and against no other voter;
//! - always: the sink never takes a token older than one it took before;
//! - always: the sink takes effects of one holder per epoch, and only under
//!   a certificate a holder acquired; an equivocation that reaches it
//!   convicts the liar and no other voter;
//! - sometimes, with a liar: the sink convicts it;
//! - leads to: once calm, some candidate has the hold;
//! - leads to: once calm, no holder is superseded unless a voter declared
//!   it dead before calm and its epoch was granted before calm too, and
//!   none that acquired or confirmed while calm stops for want of a
//!   confirm;
//! - sometimes: a second tenure begins (the model is not vacuous).
//!
//! Nothing here asks that two candidates never hold at once: a holder that
//! has not yet learned of a newer epoch still holds in its own eyes, and
//! the sink's fence is what stops its effects.

mod share;

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    Certificate, Fence, FenceRefusal, HoldCandidate, HoldConfig, HoldEvent, HoldRequest, HoldVoter,
    Holder, Instance, Output, PeerMessage, Proof, RecoveryAnswer, RoundId, SignedReply, SinkFence,
    StopReason, Verdict, VoteSeal, VoterDurable, VoterRecovery, VoterSet, Wish,
    answered_once_recovered, next_token, recovering,
};
use stateright::{Fairness, Model, Property};

use crate::flight::Flight;
use crate::waits_model::per_attempt;
use crate::{MODEL, ModelKey, Mutant, TRUSTING, answer, lie};

/// The process that forges a certificate, outside the hold.
pub const FORGER: WorkerId = 66;

/// The member that takes the holders' effects.
pub const SINK: WorkerId = 0;

/// Rounds enough to acquire the hold from any state once calm: a release
/// under way runs out, the wait after it, and an attempt that a stray grant
/// holds up, with the wait after that.
const ACQUIRE: u64 = 10;

/// A message in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a candidate to a voter.
    Request(HoldRequest),
    /// From a voter to a candidate, signed, with the voter's incarnation
    /// and the recoveries it recorded.
    Reply(SignedReply, u64, Vec<(WorkerId, u64)>),
    /// From a candidate to a voter: its pre-votes of this round and older
    /// ones wait no more.
    Withdraw(RoundId),
    /// From a voter that recovers to another.
    Recover,
    /// The answer to it.
    Recovery(RecoveryAnswer),
    /// Between candidates.
    Peer(PeerMessage),
    /// An effect of the holder that this certificate names, to the sink.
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

/// The messages in flight, in the order they were sent ([`Flight`]), each
/// marked if postponed to the next round. A peer message also has its
/// place on its link, from the oldest, and only the oldest of a link is
/// handled next, as a link delivers in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Net(Flight<(Envelope, bool, u8)>);

impl Net {
    /// The place of the oldest copy of `e` in flight.
    fn find(&self, e: &Envelope) -> Option<usize> {
        self.0.position(|(x, _, _)| x == e)
    }

    /// Whether `a` and `b` are peer messages on one link.
    fn same_link(a: &Envelope, b: &Envelope) -> bool {
        matches!((&a.msg, &b.msg), (Msg::Peer(_), Msg::Peer(_))) && a.from == b.from && a.to == b.to
    }

    /// Puts `e` in flight, after every message in flight. A message like
    /// one already in flight is one with it, but on a peer link, which
    /// carries each message it is given, so a second `back` like the first
    /// rides behind it, as its own message, after the first's place.
    pub(crate) fn insert(&mut self, e: Envelope) {
        let place = (self.0.iter())
            .filter(|(x, _, _)| Self::same_link(x, &e))
            .count();
        let place = u8::try_from(place).unwrap_or(u8::MAX);
        match e.msg {
            Msg::Peer(_) => self.0.send((e, false, place)),
            _ => {
                let same = |(x, _, _): &(Envelope, bool, u8)| *x == e;
                if self.0.first(same).is_none() {
                    self.0.send((e, false, place));
                }
            }
        }
    }

    /// Takes `e` out of flight: of copies on a peer link, the oldest.
    pub(crate) fn remove(&mut self, e: &Envelope) {
        if let Some(i) = self.find(e) {
            let (gone, _, place) = self.0.take(i);
            for (x, _, p) in self.0.iter_mut() {
                if Self::same_link(x, &gone) && *p > place {
                    *p -= 1;
                }
            }
        }
    }

    /// Takes out every peer message to or from `member`, as its peer links
    /// close when it crashes: the messages taken. A request, a reply or a
    /// withdrawal in flight stays, and may come late or be lost by a fault
    /// of its own: one sent to or by the earlier lifetime that comes after
    /// the crash is a case that the voters and candidates must take, as
    /// one a link took before it closed and handed over after.
    fn cut(&mut self, member: WorkerId) -> Vec<Envelope> {
        let cut =
            |e: &Envelope| (e.from == member || e.to == member) && matches!(e.msg, Msg::Peer(_));
        let gone: Vec<Envelope> = (self.0.iter())
            .filter(|(e, _, _)| cut(e))
            .map(|(e, _, _)| e.clone())
            .collect();
        // No link of `member` is left, so no place on one changes.
        self.0.retain(|(e, _, _)| !cut(e));
        gone
    }

    fn postpone(&mut self, e: &Envelope) {
        if let Some(i) = self.find(e)
            && let Some(entry) = self.0.get_mut(i)
        {
            entry.1 = true;
        }
    }

    /// The next message to handle in this round, the first sent that is
    /// not postponed and is the oldest on its link.
    fn next(&self) -> Option<&Envelope> {
        self.0
            .first(|(_, later, place)| !later && *place == 0)
            .map(|(e, _, _)| e)
    }

    /// Every message in flight.
    pub(crate) fn all(&self) -> impl Iterator<Item = &Envelope> {
        self.0.iter().map(|(e, _, _)| e)
    }

    fn new_round(&mut self) {
        for entry in self.0.iter_mut() {
            entry.1 = false;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Voter {
    Up(Box<HoldVoter>),
    Down(VoterDurable),
    /// Back without its state: it recovers before it votes.
    Recovering(VoterRecovery),
}

impl Voter {
    fn durable(&self) -> VoterDurable {
        match self {
            Self::Up(v) => v.durable(),
            Self::Down(d) => d.clone(),
            Self::Recovering(_) => VoterDurable::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateNode {
    incarnation: u64,
    candidate: HoldCandidate,
    /// It has taken (or skipped) its round in this model round.
    ticked: bool,
    /// A voter declared it dead, before calm. A verdict names a worker,
    /// not one of its lifetimes, so it outlives a crash; calm corrects it.
    accused: bool,
    /// The token it last sent an effect under.
    acted: Option<Stamp>,
    /// An attempt is under way, and the newest epoch acquired by anyone
    /// when it started.
    attempting: bool,
    floor: Option<Stamp>,
}

/// The sink: a fence that checks certificates, or under
/// [`Mutant::PlainSink`] one that checks tokens alone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Sink {
    Fence(Fence<Holder>),
    Plain(SinkFence<Holder>),
}

impl Sink {
    fn newest(&self) -> Option<Stamp> {
        match self {
            Sink::Fence(f) => f.newest(),
            Sink::Plain(f) => f.newest(),
        }
    }
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    /// Rounds so far.
    pub round: u64,
    /// Faults have ended.
    pub calm: bool,
    voters: Vec<Voter>,
    /// Each voter's incarnation, and the recoveries it recorded, which
    /// survive its crashes.
    lives: Vec<u64>,
    recorded: Vec<BTreeMap<WorkerId, u64>>,
    candidates: Vec<CandidateNode>,
    net: Net,
    sink: Sink,
    faults: u8,
    crashed: bool,
    /// The epochs acquired so far.
    pub epochs: BTreeSet<Stamp>,
    /// The newest epoch of any tenure so far.
    pub newest: Option<Stamp>,
    /// Two tenures began under one epoch.
    pub shared: bool,
    /// A tenure began under an epoch not newer than one acquired before its
    /// attempt started.
    pub regressed: bool,
    /// The sink took a token older than one it took before.
    pub sink_regressed: bool,
    /// The certificates acquired so far.
    pub certificates: BTreeSet<Certificate>,
    /// The holder whose effects the sink took, by epoch.
    pub sink_took: BTreeMap<Stamp, Holder>,
    /// The sink took effects of two holders in one epoch.
    pub sink_split: bool,
    /// The sink took an effect under a certificate no holder acquired.
    pub sink_forged: bool,
    /// A candidate sent a voter a pre-vote of a round that it had withdrawn
    /// there already, or an older one: a voter that forgot that round
    /// would answer it otherwise.
    pub late_pre_vote: bool,
    /// Two certificates for one epoch did not prove that the liar lied, or
    /// proved it of another voter; or a conviction at the sink did.
    pub wrongly: bool,
    /// The sink convicted a voter of lying.
    pub convicted: bool,
    /// The forger sent its effect.
    pub forged: bool,
    /// While calm, a holder lost the hold without giving it up or being
    /// declared dead.
    pub lost: bool,
    /// The newest token any voter had granted when calm began: a newer one
    /// was granted while calm.
    pub calm_from: Option<Stamp>,
    /// The one handover happened.
    pub handed: bool,
    /// The one write happened.
    pub wrote: bool,
    /// The newest state version written.
    pub version: u64,
    /// A successor took a handover while behind its former holder's state
    /// version.
    pub blind: bool,
    /// A voter that lost its state recovered, and voted for an epoch
    /// since.
    pub recovered_voted: bool,
    /// The voters that recovered.
    recovered: BTreeSet<WorkerId>,
    /// By voter and candidate: the newest request of the candidate that
    /// the voter could not vote on yet, as it recovers. It decides it once
    /// it has recovered; a crash of either, or a close of their link, drops
    /// it, and the candidate asks again over the next link. With it, whether
    /// the voter refused it already as `recovering`, as a release it could
    /// not come to vote on.
    kept: BTreeMap<(WorkerId, WorkerId), (HoldRequest, bool)>,
    /// The first two candidates' view still ranks them opposite to the
    /// voters'.
    pub split: bool,
    /// The candidates whose program does not want the hold, one bit each.
    pub unwanted: u8,
    /// Changes of wish left.
    wishes: u8,
    /// The messages handled in this round so far, and, with the
    /// allowance, the events of this round.
    steps: u16,
    events: u16,
    /// The events of the run so far.
    spent: u16,
    /// A round handled more messages than the allowance of every event
    /// of the run so far.
    pub flood: bool,
    /// A round handled more messages than its allowance.
    pub storm: bool,
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The next round begins.
    Round,
    /// The next round begins, and faults end.
    Calm,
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
    /// A candidate skips its round.
    Stall(WorkerId),
    /// The holder sends an effect to the sink.
    Act(WorkerId),
    /// A voter is told that a candidate it names as holder is dead.
    Accuse(WorkerId, WorkerId),
    /// A holder is told that membership suspects it.
    Suspect(WorkerId),
    /// A candidate that is not idle is told that all voters are out of
    /// reach.
    OutOfReach(WorkerId),
    /// A member crashes. A candidate starts again at once.
    Crash(WorkerId),
    /// The forger sends the sink an effect under a made-up certificate.
    Forge,
    /// A crashed voter starts again.
    Restart(WorkerId),
    /// A crashed voter starts again without its state.
    RestartLost(WorkerId),
    /// The holder hands the hold to the other candidate's lifetime.
    HandOver(WorkerId, WorkerId),
    /// The holder writes: its state version rises past the others'.
    Write(WorkerId),
    /// Membership's view change: the views agree on the ranks again.
    View,
    /// A member that does not hold gives the hold up, or wants it again.
    Wish(WorkerId),
}

/// The hold model: the configuration, the bounds and the fault budget.
#[derive(Clone, Debug)]
pub struct HoldModel {
    /// The hold's voters and round counts.
    pub config: HoldConfig,
    /// The candidates, best rank first.
    pub candidates: Vec<WorkerId>,
    /// Faults end at this round at the latest.
    pub calm_by: u64,
    /// The run ends at this round.
    pub horizon: u64,
    /// Faults of any kind per run.
    pub faults: u8,
    /// The holder may hand the hold to the other candidate once, and write
    /// once, which raises its state version past the other's.
    pub handovers: bool,
    /// A planted bug, or none.
    pub mutant: Mutant,
    /// Also check the liveness properties, which take a search of their
    /// own.
    pub liveness: bool,
    /// The voter that equivocates, if any.
    pub liar: Option<WorkerId>,
    /// The forger sends the sink one effect under a made-up certificate.
    pub forge: bool,
    /// A crashed voter may come back without its state.
    pub amnesia: bool,
    /// Voters forget a withdrawn round once no pre-vote that it concerns
    /// is under way. `false` keeps every one, to check that forgetting
    /// changes no answer.
    pub prune: bool,
    /// The first two candidates start with a view that ranks them in the
    /// order opposite to the voters', until a view change before calm.
    pub split: bool,
    /// Changes of wish before calm.
    pub wishes: u8,
    /// Count each round's messages against the allowance per event.
    pub allowance: bool,
    /// The share of the runs searched, as `(i, n)`, share `i` of `n`. It
    /// holds the runs whose second fault is of class `i`, and those with
    /// fewer than two faults (see the module's shares). `(0, 1)` is every
    /// run.
    pub share: (u8, u8),
}

impl HoldModel {
    /// Three voters and two candidates; faults during the first `calm_by`
    /// rounds, at most `faults` of them; a run of `calm_by + 14` rounds.
    pub fn new(calm_by: u64, faults: u8) -> Self {
        let config = HoldConfig::new([1, 2, 3])
            .map(|c| c.with_scheme(MODEL))
            .expect("voters");
        Self {
            config,
            candidates: vec![10, 11],
            calm_by,
            horizon: calm_by + ACQUIRE + 4,
            faults,
            handovers: false,
            mutant: Mutant::None,
            liveness: true,
            liar: None,
            forge: false,
            amnesia: false,
            prune: true,
            split: false,
            wishes: 0,
            allowance: false,
            share: (0, 1),
        }
    }

    /// The voters' keys, as the sink pins them.
    fn voter_set(&self) -> VoterSet {
        VoterSet::new(
            Instance::default(),
            self.voters().iter().map(|&v| ModelKey(v).public()),
        )
    }

    fn new_sink(&self) -> Sink {
        match self.mutant {
            Mutant::PlainSink => Sink::Plain(SinkFence::new()),
            Mutant::TrustingFence => Sink::Fence(Fence::with_scheme(self.voter_set(), TRUSTING)),
            _ => Sink::Fence(Fence::with_scheme(self.voter_set(), MODEL)),
        }
    }

    /// Whether `proofs` convict the liar, and only the liar.
    fn convict_liar(&self, proofs: &[Proof]) -> bool {
        !proofs.is_empty()
            && proofs.iter().all(|p| {
                let certified = |c: &Certificate| c.verify(&self.voter_set(), MODEL).is_ok();
                p.verify(MODEL, certified)
                    && self.liar.is_some_and(|l| p.liar() == ModelKey(l).public())
            })
    }

    /// The voters.
    pub fn voters(&self) -> &[WorkerId] {
        self.config.voters()
    }

    /// A voter's withdrawn round matters only to a pre-vote of it or an
    /// older one still under way: once none is, it is forgotten, which
    /// changes no answer and merges states that differ only in it.
    fn forget_withdrawn(&self, w: &mut World) {
        let net = &w.net;
        for (&id, voter) in self.voters().iter().zip(&mut w.voters) {
            if let Voter::Up(voter) = voter {
                voter.forget_withdrawn_unless(|from, withdrawn| {
                    net.all().any(|e| {
                        e.from == from
                            && e.to == id
                            && matches!(
                                e.msg,
                                Msg::Request(
                                    HoldRequest::PreVote { round, .. }
                                    | HoldRequest::Grant { round, .. }
                                    | HoldRequest::Release { round, waits: true, .. }
                                ) if round <= withdrawn
                            )
                    })
                });
            }
        }
    }

    /// A `back` that a link lost: its sender hears that no way took it, as
    /// the runtime tells it.
    fn back_lost(&self, w: &mut World, e: &Envelope) {
        if let Msg::Peer(PeerMessage::Back { .. }) = e.msg
            && let Some(c) = self.candidate_index(e.from)
        {
            let out = w.candidates[c].candidate.back_lost(e.to);
            self.outputs(w, c, out);
        }
    }

    /// Whether a candidate wants the hold that the voters can grant: one
    /// not behind the newest state version written. One behind waits for
    /// its state to catch up, which is not the hold's to bring.
    fn wanted(&self, w: &World) -> bool {
        (w.candidates.iter().enumerate())
            .any(|(c, n)| w.unwanted & (1 << c) == 0 && n.candidate.version() >= w.version)
    }

    /// The messages one attempt of a candidate may send (protocol section
    /// 7.5, attempts per event).
    pub fn per_attempt(&self) -> u32 {
        let n = self.voters().len() as u32;
        per_attempt(n, n, self.candidates.len() as u32)
    }

    /// Counts `action` against the round's allowance: a delivery is a
    /// message, anything else an event (see the module's allowance).
    fn count(&self, w: &mut World, action: &Action) {
        let c = self.candidates.len() as u32;
        let event = match action {
            Action::Deliver(_) => {
                w.steps = w.steps.saturating_add(1);
                false
            }
            // A copy is a message more, and its fault an event.
            Action::Duplicate(_) => {
                w.steps = w.steps.saturating_add(1);
                true
            }
            // A new round starts its count afresh (see `new_round`).
            Action::Round | Action::Calm => return,
            _ => true,
        };
        if event {
            w.spent = w.spent.saturating_add(1);
            if self.allowance {
                w.events = w.events.saturating_add(1);
            }
        }
        let run = (1 + u32::from(w.spent)) * c * self.per_attempt();
        w.flood |= u32::from(w.steps) > run;
        if self.allowance {
            let allowed = (1 + u32::from(w.events)) * c * self.per_attempt();
            w.storm |= u32::from(w.steps) > allowed;
        }
    }

    fn voter_index(&self, id: WorkerId) -> Option<usize> {
        self.voters().iter().position(|&v| v == id)
    }

    fn candidate_index(&self, id: WorkerId) -> Option<usize> {
        self.candidates.iter().position(|&c| c == id)
    }

    /// What candidate `c`'s program wants: the hold, unless it gave it up.
    fn wish(w: &World, c: usize) -> Wish {
        match w.unwanted & (1 << c) {
            0 => Wish::Hold,
            _ => Wish::Nothing,
        }
    }

    fn new_candidate(&self, i: usize, incarnation: u64) -> CandidateNode {
        CandidateNode {
            incarnation,
            candidate: HoldCandidate::new(
                self.candidates[i],
                incarnation,
                self.config.clone(),
                i as u32,
            ),
            ticked: false,
            accused: false,
            acted: None,
            attempting: false,
            floor: None,
        }
    }

    /// The candidates that have the hold in their own eyes, with their
    /// tokens.
    pub fn holders(&self, w: &World) -> Vec<(WorkerId, Stamp)> {
        w.candidates
            .iter()
            .zip(&self.candidates)
            .filter_map(|(c, &id)| Some((id, c.candidate.holding()?)))
            .collect()
    }

    /// One line about `w`: round, voters and candidates.
    pub fn describe(&self, w: &World) -> String {
        let mut out = format!("r={}{}", w.round, if w.calm { " calm" } else { "" });
        for (v, id) in w.voters.iter().zip(self.voters()) {
            let d = v.durable();
            let up = match v {
                Voter::Up(_) => "",
                Voter::Down(_) => " down",
                Voter::Recovering(_) => " recovering",
            };
            let holder = d
                .holder
                .map(|h| format!("{}@{}", h.worker, h.incarnation))
                .unwrap_or_default();
            let released = if d.released { " released" } else { "" };
            out += &format!(" | v{id}{up} e{}->{holder}{released}", d.highest.epoch);
        }
        for (c, id) in w.candidates.iter().zip(&self.candidates) {
            let h = c.candidate.holding().map(|t| t.epoch);
            out += &format!(" | c{id}@{} holds {h:?}", c.incarnation);
        }
        out += &format!(" | faults left {}", w.faults);
        if w.lost {
            out += " | LOST";
        }
        if w.sink_split || w.sink_forged || w.wrongly {
            out += " | SINK OR PROOF WRONG";
        }
        if w.convicted {
            out += " | liar convicted";
        }
        out
    }

    /// One line about action `a`.
    pub fn describe_action(&self, a: &Action) -> String {
        match a {
            Action::Deliver(e) | Action::Postpone(e) | Action::Duplicate(e) | Action::Lose(e) => {
                let verb = match a {
                    Action::Deliver(_) => "deliver",
                    Action::Postpone(_) => "POSTPONE",
                    Action::Duplicate(_) => "DUPLICATE",
                    _ => "LOSE",
                };
                format!("{verb} {}->{} {:?}", e.from, e.to, e.msg)
            }
            Action::Stall(_)
            | Action::Accuse(..)
            | Action::Suspect(_)
            | Action::OutOfReach(_)
            | Action::Crash(_)
            | Action::Forge => format!("{a:?}").to_uppercase(),
            a => format!("{a:?}"),
        }
    }

    /// Carries out what candidate `i` asked for, and notes whether an
    /// attempt began or ended.
    fn outputs(&self, w: &mut World, i: usize, out: Vec<Output>) {
        let from = self.candidates[i];
        for o in out {
            match o {
                Output::Request(to, r) => {
                    if let HoldRequest::PreVote { round, .. } = r
                        && let Some(Voter::Up(voter)) = self.voter_index(to).map(|v| &w.voters[v])
                        && voter.withdrawn(from).is_some_and(|gone| gone >= round)
                    {
                        w.late_pre_vote = true;
                    }
                    w.net.insert(Envelope {
                        from,
                        to,
                        msg: Msg::Request(r),
                    });
                }
                Output::Peer(to, m) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Peer(m),
                }),
                Output::Withdraw(to, round) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Withdraw(round),
                }),
                Output::Event(HoldEvent::Acquired { token, certificate }) => {
                    // A second certificate for this epoch, for another
                    // holder, must hold a proof against the liar alone.
                    for other in &w.certificates {
                        if other.token == token && other.holder != certificate.holder {
                            let proofs = Proof::between(&Instance::default(), other, &certificate);
                            w.wrongly |= !self.convict_liar(&proofs);
                        }
                    }
                    w.certificates.insert(certificate);
                    let c = &mut w.candidates[i];
                    if c.floor.is_some_and(|f| token <= f) {
                        w.regressed = true;
                    }
                    if !w.epochs.insert(token) {
                        w.shared = true;
                    }
                    w.newest = w.newest.max(Some(token));
                    // A grant made while calm, on true verdicts, ends an
                    // accusation; one made before calm may already be
                    // superseded by it.
                    if w.calm && w.calm_from.is_none_or(|from| token > from) {
                        c.accused = false;
                    }
                }
                Output::Event(HoldEvent::Stopped { reason, .. }) => {
                    let newest = w.version;
                    let c = &mut w.candidates[i];
                    let lost = match reason {
                        StopReason::Superseded => !c.accused,
                        // A holder behind the newest write may have been
                        // granted by a quorum that missed the write: it
                        // stops once a voter that saw it says so, as it
                        // must.
                        StopReason::Behind => !c.accused && c.candidate.version() >= newest,
                        // Membership is right while calm: all are in reach.
                        StopReason::OutOfReach => true,
                        StopReason::Released | StopReason::HandingOver { .. } => false,
                    };
                    w.lost |= w.calm && lost;
                }
                Output::Event(
                    HoldEvent::Confirmed { .. }
                    | HoldEvent::Unconfirmed { .. }
                    | HoldEvent::HandedOver { .. }
                    | HoldEvent::NotHandedOver { .. }
                    | HoldEvent::Released { .. }
                    | HoldEvent::Refused { .. }
                    | HoldEvent::Moving,
                ) => {}
            }
        }
        let c = &mut w.candidates[i];
        let attempting = c.candidate.is_attempting();
        if attempting && !c.attempting {
            c.floor = w.newest;
        }
        c.attempting = attempting;
    }

    fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(request) => {
                let (Some(v), Some(c)) = (self.voter_index(to), self.candidate_index(from)) else {
                    return;
                };
                let incarnation = w.candidates[c].incarnation;
                if matches!(w.voters[v], Voter::Down(_)) {
                    let round = request.round();
                    let out = w.candidates[c].candidate.unreachable(to, round);
                    self.outputs(w, c, out);
                    return;
                }
                if let Voter::Recovering(r) = &w.voters[v]
                    && r.may_end(|x| self.reaches(w, x))
                {
                    // It cannot vote yet: it answers nothing now, and
                    // decides the newest request once it has recovered.
                    // One whose recovery waits only for voters that are
                    // down cannot come to vote, and refuses below.
                    Self::keep(&mut w.kept, (to, from), request, false);
                    return;
                }
                let reply = match &mut w.voters[v] {
                    Voter::Down(_) => return,
                    Voter::Recovering(_) => {
                        // A release it keeps all the same, refused once, and
                        // decides once it has recovered.
                        if answered_once_recovered(&request)
                            && self.mutant != Mutant::ForgetsRefused
                        {
                            Self::keep(&mut w.kept, (to, from), request.clone(), true);
                        }
                        recovering(&request)
                    }
                    Voter::Up(voter) => {
                        // The link names the sender's lifetime.
                        voter.lifetime(from, incarnation);
                        if self.liar == Some(to) {
                            lie(from, incarnation, &request)
                        } else {
                            let (at, faults) = (self.config.instance(), self.config.faults());
                            let voters = self.config.voters();
                            let proven = request.proves(from, at, voters, &[], faults, MODEL);
                            answer(self.mutant, voter, from, 0, &request, proven)
                        }
                    }
                };
                if w.recovered.contains(&to)
                    && matches!(reply, noxerve_replication::hold::HoldReply::Granted { .. })
                {
                    w.recovered_voted = true;
                }
                let signed = SignedReply::sign(
                    reply,
                    from,
                    &Instance::default(),
                    0,
                    w.lives[v],
                    &ModelKey(to),
                );
                let recorded = w.recorded[v].iter().map(|(&w, &i)| (w, i)).collect();
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Reply(signed, w.lives[v], recorded),
                });
                self.due(w, v);
            }
            Msg::Withdraw(round) => {
                let Some(v) = self.voter_index(to) else {
                    return;
                };
                if let Voter::Up(voter) = &mut w.voters[v] {
                    voter.withdraw(from, round);
                    self.due(w, v);
                }
                if w.kept
                    .get(&(to, from))
                    .is_some_and(|(k, _)| k.round() <= round)
                {
                    w.kept.remove(&(to, from));
                }
            }
            Msg::Recover => {
                let (Some(v), Some(r)) = (self.voter_index(to), self.voter_index(from)) else {
                    return;
                };
                let Voter::Up(voter) = &w.voters[v] else {
                    return;
                };
                // Recorded, durably, before the answer leaves.
                let answer = RecoveryAnswer {
                    resolved: true,
                    durable: voter.durable(),
                    moving: voter.moving().clone(),
                    set: self.voters().to_vec(),
                    awaits: Vec::new(),
                    recorded: w.recorded[v].iter().map(|(&w, &i)| (w, i)).collect(),
                };
                let known = w.recorded[v].entry(from).or_default();
                *known = (*known).max(w.lives[r]);
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Recovery(answer),
                });
            }
            Msg::Recovery(answer) => {
                let Some(v) = self.voter_index(to) else {
                    return;
                };
                let Voter::Recovering(recovery) = &mut w.voters[v] else {
                    return;
                };
                let _ = recovery.handle(from, self.voters(), answer, &Instance::default(), MODEL);
                if let Some(done) = recovery.done() {
                    let voter = HoldVoter::from_durable(done.durable).with_moving(done.moving);
                    w.voters[v] = Voter::Up(Box::new(voter));
                    w.recorded[v].extend(done.recorded);
                    w.recovered.insert(to);
                    self.answer_kept(w, to, true);
                } else {
                    // It may wait only for voters that are down now.
                    self.refuse_kept(w);
                }
            }
            Msg::Reply(reply, life, recovered) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                // The planted bug drops the recoveries that the reply
                // names, not the incarnation it comes from: a vote counts
                // only in that one.
                let recovered = match self.mutant {
                    Mutant::UnfencedRecovery => Vec::new(),
                    _ => recovered,
                };
                (w.candidates[c].candidate).lifetime_of(from, life, &recovered);
                let out = w.candidates[c].candidate.handle(from, reply);
                self.outputs(w, c, out);
            }
            Msg::Peer(m) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                let sent = match &m {
                    PeerMessage::TakeOver { version, .. } => Some(*version),
                    PeerMessage::Back { .. } | PeerMessage::Unreleased { .. } => None,
                };
                let before = w.candidates[c].candidate.holding();
                let m = match (self.mutant, m) {
                    (
                        Mutant::BlindHandover,
                        PeerMessage::TakeOver {
                            token,
                            certificate,
                            back,
                            failed,
                            ..
                        },
                    ) => PeerMessage::TakeOver {
                        token,
                        certificate,
                        version: 0,
                        back,
                        failed,
                    },
                    (_, m) => m,
                };
                let out = w.candidates[c].candidate.handle_peer(from, m);
                let node = &w.candidates[c].candidate;
                if let Some(sent) = sent
                    && before.is_none()
                    && node.holding().is_some()
                    && node.version() < sent
                {
                    w.blind = true;
                }
                self.outputs(w, c, out);
            }
            Msg::Effect(certificate) => {
                let (token, holder) = (certificate.token, certificate.holder);
                let before = w.sink.newest();
                let taken = match &mut w.sink {
                    Sink::Fence(f) => match f.accept(token, &certificate, holder) {
                        Ok(()) => true,
                        Err(FenceRefusal::Equivocation(proofs)) => {
                            w.convicted = true;
                            w.wrongly |= !self.convict_liar(&proofs);
                            false
                        }
                        Err(_) => false,
                    },
                    Sink::Plain(f) => f.accept(token, holder).is_ok(),
                };
                if !taken {
                    return;
                }
                if before.is_some_and(|b| token < b) {
                    w.sink_regressed = true;
                }
                if *w.sink_took.entry(token).or_insert(holder) != holder {
                    w.sink_split = true;
                }
                if !w
                    .certificates
                    .iter()
                    .any(|c| c.token == token && c.holder == holder)
                {
                    w.sink_forged = true;
                }
            }
        }
    }

    /// Sends what voter `v`, which recovers, asks for.
    fn ask(&self, w: &mut World, v: usize, to: Vec<WorkerId>) {
        let from = self.voters()[v];
        for to in to {
            w.net.insert(Envelope {
                from,
                to,
                msg: Msg::Recover,
            });
        }
    }

    /// Sends what voter `v` answers waiting pre-votes now.
    fn due(&self, w: &mut World, v: usize) {
        let Voter::Up(voter) = &mut w.voters[v] else {
            return;
        };
        let id = self.voters()[v];
        while let Some((to, reply)) = voter.due() {
            let signed = SignedReply::sign(
                reply,
                to,
                &Instance::default(),
                0,
                w.lives[v],
                &ModelKey(id),
            );
            let recorded = w.recorded[v].iter().map(|(&w, &i)| (w, i)).collect();
            w.net.insert(Envelope {
                from: id,
                to,
                msg: Msg::Reply(signed, w.lives[v], recorded),
            });
        }
    }

    /// The link between `candidate` and `voter` closed: both ends hear of
    /// it.
    fn link_closed(&self, w: &mut World, candidate: WorkerId, voter: WorkerId) {
        let (Some(c), Some(v)) = (self.candidate_index(candidate), self.voter_index(voter)) else {
            return;
        };
        w.kept.remove(&(voter, candidate));
        if let Voter::Up(up) = &mut w.voters[v] {
            up.link_closed(candidate, 0);
            self.due(w, v);
        }
        let out = w.candidates[c].candidate.link_closed(voter);
        self.outputs(w, c, out);
    }

    /// Whether voter `voter` can answer now: it is not down.
    fn reaches(&self, w: &World, voter: WorkerId) -> bool {
        self.voter_index(voter)
            .is_some_and(|v| !matches!(w.voters[v], Voter::Down(_)))
    }

    /// Each recovering voter whose recovery waits only for voters that are
    /// down cannot come to vote: it decides again the requests it kept,
    /// and refuses them as `recovering`, but a release refused so already,
    /// as the runtime's voter does on the events that may change that.
    fn refuse_kept(&self, w: &mut World) {
        let unable: Vec<WorkerId> = (self.voters().iter().zip(&w.voters))
            .filter(
                |(_, v)| matches!(v, Voter::Recovering(r) if !r.may_end(|x| self.reaches(w, x))),
            )
            .map(|(&id, _)| id)
            .collect();
        for voter in unable {
            self.answer_kept(w, voter, false);
        }
    }

    /// Voter `to` keeps `request` of candidate `from`, unless it keeps a
    /// later one of it.
    fn keep(
        kept: &mut BTreeMap<(WorkerId, WorkerId), (HoldRequest, bool)>,
        (to, from): (WorkerId, WorkerId),
        request: HoldRequest,
        refused: bool,
    ) {
        if kept
            .get(&(to, from))
            .is_none_or(|(k, _)| k.round() <= request.round())
        {
            kept.insert((to, from), (request, refused));
        }
    }

    /// Voter `voter` recovered, if `recovered`: it decides each request it
    /// kept, against what it holds now, as if it came now. Otherwise it
    /// decides again those it has not refused yet.
    fn answer_kept(&self, w: &mut World, voter: WorkerId, recovered: bool) {
        let ours = |&(v, _): &(WorkerId, WorkerId), &(_, refused): &(HoldRequest, bool)| {
            v == voter && (recovered || !refused)
        };
        let mine: Vec<_> = (w.kept.iter())
            .filter(|(k, kept)| ours(k, kept))
            .map(|((_, c), (request, _))| (*c, request.clone()))
            .collect();
        w.kept.retain(|k, kept| !ours(k, kept));
        for (from, request) in mine {
            let msg = Msg::Request(request);
            self.deliver(
                w,
                Envelope {
                    from,
                    to: voter,
                    msg,
                },
            );
        }
    }

    fn new_round(&self, w: &mut World) {
        w.round += 1;
        w.steps = 0;
        w.events = 0;
        w.net.new_round();
        for v in 0..w.voters.len() {
            if let Voter::Recovering(r) = &mut w.voters[v] {
                let ask = r.tick();
                self.ask(w, v, ask);
            }
        }
        for c in &mut w.candidates {
            c.ticked = false;
        }
    }

    /// Whether voter `v` names candidate `c`'s current lifetime as holder.
    fn names(&self, w: &World, v: usize, c: usize) -> bool {
        let Voter::Up(voter) = &w.voters[v] else {
            return false;
        };
        voter.holding().is_some_and(|h| {
            h.worker == self.candidates[c] && h.incarnation == w.candidates[c].incarnation
        })
    }
}

impl HoldModel {
    /// The actions of state `w`, before a share keeps its own.
    fn offered(&self, w: &World, actions: &mut Vec<Action>) {
        if w.storm || w.flood {
            return;
        }
        let faulty = !w.calm && w.faults > 0;
        // Within a round: the next message, then the next candidate's round.
        if let Some(e) = w.net.next() {
            actions.push(Action::Deliver(e.clone()));
            // A peer message rides a link: in order, once, or lost.
            if faulty && !matches!(e.msg, Msg::Peer(_)) {
                actions.push(Action::Postpone(e.clone()));
                actions.push(Action::Duplicate(e.clone()));
            }
            if faulty {
                actions.push(Action::Lose(e.clone()));
            }
            return;
        }
        if let Some(c) = w.candidates.iter().position(|c| !c.ticked) {
            actions.push(Action::Tick(self.candidates[c]));
            if faulty {
                actions.push(Action::Stall(self.candidates[c]));
            }
            return;
        }
        // Between rounds.
        if w.calm {
            if w.round < self.horizon {
                actions.push(Action::Round);
            }
            return;
        }
        // One effect per tenure is enough to check the fence.
        let acting = w
            .candidates
            .iter()
            .zip(&self.candidates)
            .find(|(c, _)| c.candidate.holding().is_some_and(|t| c.acted != Some(t)));
        if let Some((_, &id)) = acting {
            actions.push(Action::Act(id));
            return;
        }
        if self.forge && !w.forged {
            actions.push(Action::Forge);
        }
        if self.handovers {
            for (c, &id) in w.candidates.iter().zip(&self.candidates) {
                if c.candidate.holding().is_none() {
                    continue;
                }
                if !w.wrote {
                    actions.push(Action::Write(id));
                }
                if !w.handed {
                    for &other in self.candidates.iter().filter(|&&o| o != id) {
                        actions.push(Action::HandOver(id, other));
                    }
                }
            }
        }
        if w.round < self.calm_by {
            actions.push(Action::Round);
        }
        if w.wishes > 0 {
            for (c, &id) in w.candidates.iter().zip(&self.candidates) {
                if c.candidate.holding().is_none() {
                    actions.push(Action::Wish(id));
                }
            }
        }
        if w.split {
            // Membership's view change comes before calm.
            actions.push(Action::View);
        } else {
            actions.push(Action::Calm);
        }
        if w.faults > 0 {
            for c in 0..w.candidates.len() {
                for v in 0..w.voters.len() {
                    if self.names(w, v, c) {
                        actions.push(Action::Accuse(self.voters()[v], self.candidates[c]));
                    }
                }
                if w.candidates[c].candidate.holding().is_some() {
                    actions.push(Action::Suspect(self.candidates[c]));
                }
                if !w.candidates[c].candidate.is_idle() {
                    actions.push(Action::OutOfReach(self.candidates[c]));
                }
            }
        }
        let crash = w.faults > 0 && !w.crashed;
        for (v, &id) in w.voters.iter().zip(self.voters()) {
            match v {
                Voter::Up(_) if crash => actions.push(Action::Crash(id)),
                Voter::Up(_) | Voter::Recovering(_) => {}
                Voter::Down(_) => {
                    actions.push(Action::Restart(id));
                    if self.amnesia {
                        actions.push(Action::RestartLost(id));
                    }
                }
            }
        }
        if crash {
            actions.extend(self.candidates.iter().map(|&id| Action::Crash(id)));
        }
    }
}

impl Model for HoldModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        vec![World {
            round: 0,
            calm: false,
            voters: self
                .voters()
                .iter()
                .map(|_| Voter::Up(Box::new(HoldVoter::new())))
                .collect(),
            lives: vec![1; self.voters().len()],
            recorded: vec![BTreeMap::new(); self.voters().len()],
            candidates: (0..self.candidates.len())
                .map(|i| self.new_candidate(i, 1))
                .collect(),
            net: Net::default(),
            sink: self.new_sink(),
            faults: self.faults,
            crashed: false,
            epochs: BTreeSet::new(),
            newest: None,
            shared: false,
            regressed: false,
            sink_regressed: false,
            certificates: BTreeSet::new(),
            sink_took: BTreeMap::new(),
            sink_split: false,
            sink_forged: false,
            late_pre_vote: false,
            wrongly: false,
            convicted: false,
            forged: false,
            lost: false,
            calm_from: None,
            handed: false,
            wrote: false,
            version: 0,
            blind: false,
            recovered_voted: false,
            recovered: BTreeSet::new(),
            kept: BTreeMap::new(),
            split: false,
            unwanted: 0,
            wishes: self.wishes,
            steps: 0,
            events: 0,
            spent: 0,
            flood: false,
            storm: false,
        }]
        .into_iter()
        .map(|mut w| {
            if self.split {
                w.split = true;
                for (c, node) in w.candidates.iter_mut().enumerate() {
                    let out = node.candidate.set_rank(1 - c as u32);
                    assert!(out.is_empty(), "an idle candidate sends nothing");
                }
            }
            w
        })
        .collect()
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        self.offered(w, actions);
        self.keep_share(w, actions);
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        self.count(&mut w, &action);
        match action {
            Action::Round => self.new_round(&mut w),
            Action::Calm => {
                self.new_round(&mut w);
                w.calm = true;
                // Calm, and each candidate's news of every voter back.
                let c = self.candidates.len();
                let back = 1 + c * (self.voters().len() + 1);
                let back = u16::try_from(back).unwrap_or(u16::MAX);
                w.spent = w.spent.saturating_add(back);
                if self.allowance {
                    w.events = back;
                }
                w.calm_from = w.voters.iter().map(|v| v.durable().highest).max();
                // Membership is right from now on: every voter is up and
                // knows every candidate alive, in its current lifetime.
                for (voter, life) in w.voters.iter_mut().zip(&mut w.lives) {
                    if let Voter::Down(d) = voter {
                        *voter = Voter::Up(Box::new(HoldVoter::from_durable(d.clone())));
                        *life += 1;
                    }
                    let Voter::Up(voter) = voter else {
                        continue;
                    };
                    for (c, &id) in w.candidates.iter().zip(&self.candidates) {
                        voter.verdict(id, Verdict::Alive);
                        voter.lifetime(id, c.incarnation);
                    }
                }
                for v in 0..w.voters.len() {
                    self.due(&mut w, v);
                }
                // Every voter is in reach and back, as the links say.
                for c in 0..w.candidates.len() {
                    let none = BTreeSet::new();
                    let mut out = w.candidates[c].candidate.voters_out_of_reach(none);
                    for &v in self.voters() {
                        out.extend(w.candidates[c].candidate.voter_back(v));
                    }
                    self.outputs(&mut w, c, out);
                }
            }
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
                let between = match e.msg {
                    Msg::Request(_) | Msg::Withdraw(_) => Some((e.from, e.to)),
                    Msg::Reply(..) => Some((e.to, e.from)),
                    _ => None,
                };
                if let Some((candidate, voter)) = between {
                    self.link_closed(&mut w, candidate, voter);
                }
                self.back_lost(&mut w, &e);
            }
            Action::Tick(id) => {
                let c = self.candidate_index(id)?;
                w.candidates[c].ticked = true;
                // Every candidate's program wants the hold, also after it
                // handed it over, as a program says at each step, unless
                // it gave the hold up.
                let wish = Self::wish(&w, c);
                let node = &mut w.candidates[c].candidate;
                node.set_wish(wish);
                let mut out = node.heartbeat();
                // As the runtime's round does (`let_go_unwanted`): a
                // program that wants the hold no more lets go of what it
                // holds or asks for, and of the naming that a release with
                // `waits` left at the voters.
                out.extend(match wish {
                    Wish::Hold => node.resume(),
                    _ if node.holding().is_some() => node.release(),
                    _ => node.abandon(),
                });
                self.outputs(&mut w, c, out);
            }
            Action::Stall(id) => {
                w.faults -= 1;
                w.candidates[self.candidate_index(id)?].ticked = true;
            }
            Action::Act(id) => {
                let c = self.candidate_index(id)?;
                let token = w.candidates[c].candidate.holding()?;
                let certificate = w.candidates[c].candidate.certificate()?.clone();
                w.candidates[c].acted = Some(token);
                w.net.insert(Envelope {
                    from: id,
                    to: SINK,
                    msg: Msg::Effect(certificate),
                });
            }
            Action::Forge => {
                // An epoch above any granted, for the forger, "signed" by
                // every voter with signatures it cannot make.
                w.forged = true;
                let token = next_token(w.newest.unwrap_or_default());
                let certificate = Certificate {
                    token,
                    holder: Holder {
                        worker: FORGER,
                        incarnation: 1,
                    },
                    votes: self
                        .voters()
                        .iter()
                        .map(|&v| VoteSeal {
                            key: ModelKey(v).public(),
                            trust: 0,
                            incarnation: 0,
                            signature: [7; 64],
                        })
                        .collect(),
                    moves: Vec::new(),
                };
                w.net.insert(Envelope {
                    from: FORGER,
                    to: SINK,
                    msg: Msg::Effect(certificate),
                });
            }
            Action::Accuse(voter, candidate) => {
                w.faults -= 1;
                let (v, c) = (self.voter_index(voter)?, self.candidate_index(candidate)?);
                let Voter::Up(v) = &mut w.voters[v] else {
                    return None;
                };
                v.verdict(candidate, Verdict::Dead);
                w.candidates[c].accused = true;
                self.due(&mut w, self.voter_index(voter)?);
            }
            Action::Suspect(id) => {
                w.faults -= 1;
                let c = self.candidate_index(id)?;
                let out = w.candidates[c].candidate.suspected();
                self.outputs(&mut w, c, out);
            }
            Action::OutOfReach(id) => {
                w.faults -= 1;
                let c = self.candidate_index(id)?;
                let voters = self.voters().iter().copied().collect();
                let out = w.candidates[c].candidate.voters_out_of_reach(voters);
                self.outputs(&mut w, c, out);
            }
            Action::Crash(id) => {
                w.faults -= 1;
                w.crashed = true;
                // Its peer links close: what was in flight on them is lost.
                for e in w.net.cut(id) {
                    if e.to == id {
                        self.back_lost(&mut w, &e);
                    }
                }
                if let Some(v) = self.voter_index(id) {
                    let d = w.voters[v].durable();
                    w.voters[v] = Voter::Down(d);
                    // What it kept to decide later is lost with it.
                    w.kept.retain(|&(voter, _), _| voter != id);
                    // A recovery may wait only for voters that are down now.
                    self.refuse_kept(&mut w);
                    // The candidates' links to it close.
                    for c in 0..w.candidates.len() {
                        let out = w.candidates[c].candidate.link_closed(id);
                        self.outputs(&mut w, c, out);
                    }
                } else {
                    let c = self.candidate_index(id)?;
                    let old = &w.candidates[c];
                    let (incarnation, ticked, accused) =
                        (old.incarnation + 1, old.ticked, old.accused);
                    // The state version is the member's stored state: it
                    // survives the crash.
                    let version = old.candidate.version();
                    w.candidates[c] = CandidateNode {
                        ticked,
                        accused,
                        ..self.new_candidate(c, incarnation)
                    };
                    w.candidates[c].candidate.set_version(version);
                    // It takes its program's wish at once, as the runtime's
                    // candidate does before each of its steps.
                    let wish = Self::wish(&w, c);
                    w.candidates[c].candidate.set_wish(wish);
                    // It starts again with the view it had.
                    if w.split && c < 2 {
                        let out = w.candidates[c].candidate.set_rank(1 - c as u32);
                        assert!(out.is_empty(), "an idle candidate sends nothing");
                    }
                    // The voters' links to it close.
                    w.kept.retain(|&(_, candidate), _| candidate != id);
                    for v in 0..w.voters.len() {
                        if let Voter::Up(voter) = &mut w.voters[v] {
                            voter.link_closed(id, 0);
                            self.due(&mut w, v);
                        }
                    }
                }
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                let d = w.voters[v].durable();
                w.voters[v] = Voter::Up(Box::new(HoldVoter::from_durable(d)));
                w.lives[v] += 1;
                // The candidates' links to it open again.
                for c in 0..w.candidates.len() {
                    let out = w.candidates[c].candidate.voter_back(id);
                    self.outputs(&mut w, c, out);
                }
            }
            Action::RestartLost(id) => {
                let v = self.voter_index(id)?;
                w.lives[v] += 1;
                w.recorded[v].clear();
                if self.mutant == Mutant::AmnesicVoter {
                    w.voters[v] = Voter::Up(Box::new(HoldVoter::new()));
                } else {
                    let set = self.voters();
                    let faults = self.config.faults();
                    let (recovery, ask) = VoterRecovery::start(id, set.to_vec(), set, faults, 1);
                    w.voters[v] = Voter::Recovering(recovery);
                    self.ask(&mut w, v, ask);
                }
                // The candidates' links to it open again.
                for c in 0..w.candidates.len() {
                    let out = w.candidates[c].candidate.voter_back(id);
                    self.outputs(&mut w, c, out);
                }
            }
            Action::HandOver(id, to) => {
                w.handed = true;
                let (c, s) = (self.candidate_index(id)?, self.candidate_index(to)?);
                let successor = Holder {
                    worker: to,
                    incarnation: w.candidates[s].incarnation,
                };
                let out = w.candidates[c].candidate.hand_over(successor);
                self.outputs(&mut w, c, out);
            }
            Action::Wish(id) => {
                w.wishes -= 1;
                let c = self.candidate_index(id)?;
                w.unwanted ^= 1 << c;
                let node = &mut w.candidates[c].candidate;
                let out = if w.unwanted & (1 << c) == 0 {
                    node.set_wish(Wish::Hold);
                    node.resume()
                } else {
                    node.set_wish(Wish::Nothing);
                    node.abandon()
                };
                self.outputs(&mut w, c, out);
            }
            Action::View => {
                w.split = false;
                for c in 0..2 {
                    let rank = c as u32;
                    let mut out = w.candidates[c].candidate.set_rank(rank);
                    // It tells each member named in its attempt that now
                    // ranks after it, as the runtime does.
                    for holder in w.candidates[c].candidate.named_holders() {
                        if self
                            .candidate_index(holder)
                            .is_some_and(|h| h as u32 > rank)
                        {
                            out.extend(w.candidates[c].candidate.tell_rank(holder));
                        }
                    }
                    self.outputs(&mut w, c, out);
                }
            }
            Action::Write(id) => {
                w.wrote = true;
                let c = &mut w.candidates[self.candidate_index(id)?];
                let version = c.candidate.version() + 1;
                c.candidate.set_version(version);
                w.version = w.version.max(version);
            }
        }
        if self.prune {
            self.forget_withdrawn(&mut w);
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("the sink never takes an older token", |_, w: &World| {
                !w.sink_regressed
            }),
            Property::always(
                "each round's messages stay within the allowance",
                |_, w: &World| !w.storm,
            ),
            Property::always(
                "no round handles more than the allowance of the run's events",
                |_, w: &World| !w.flood,
            ),
            Property::always(
                "two certificates for one epoch convict the liar alone",
                |_, w: &World| !w.wrongly,
            ),
            Property::always("the sink takes one holder per epoch", |_, w: &World| {
                !w.sink_split
            }),
            Property::always("the sink takes only certified epochs", |_, w: &World| {
                !w.sink_forged
            }),
            Property::always(
                "a successor takes no handover behind its former holder",
                |_, w: &World| !w.blind,
            ),
            Property::always(
                "no pre-vote goes out of a round withdrawn at its voter",
                |_, w: &World| !w.late_pre_vote,
            ),
            Property::sometimes("a second tenure", |_, w: &World| w.epochs.len() >= 2),
        ];
        if self.amnesia {
            properties.push(Property::sometimes(
                "a voter that lost its state recovers and votes",
                |_, w: &World| w.recovered_voted,
            ));
        }
        if self.liar.is_none() {
            properties.extend([
                Property::always("each epoch has one holder", |_, w: &World| !w.shared),
                Property::always("epochs grow from tenure to tenure", |_, w: &World| {
                    !w.regressed
                }),
            ]);
        } else {
            properties.push(Property::sometimes(
                "the sink convicts the liar",
                |_, w: &World| w.convicted,
            ));
        }
        if self.liveness {
            properties.extend([
                // From any calm moment that leaves rounds to acquire the
                // hold: a holder may stop, but another follows.
                Property::leads_to(
                    "once calm, some candidate holds",
                    |m: &Self, w: &World| w.calm && w.round + ACQUIRE <= m.horizon && m.wanted(w),
                    |m: &Self, w: &World| !m.holders(w).is_empty(),
                ),
                Property::leads_to(
                    "once calm, no holder is superseded unless declared dead",
                    |m: &Self, w: &World| w.calm && !m.holders(w).is_empty(),
                    |m: &Self, w: &World| w.round == m.horizon && !w.lost,
                ),
            ]);
        }
        properties
    }

    fn fairness(&self) -> Vec<Fairness<Self>> {
        // Rounds pass, and calm comes.
        vec![Fairness::weak(|_, a| {
            matches!(a, Action::Round | Action::Calm)
        })]
    }
}
