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
//!   in flight are handled one at a time in a fixed order, then every
//!   candidate takes one round ([`HoldCandidate::tick`]), in order. No
//!   member sees the model's round count; a candidate counts only its own.
//! - **Network.** Each message, when its turn comes, is delivered, or
//!   postponed to a later round, or lost, or delivered with a copy left in
//!   flight. Postponing delays and so reorders messages.
//! - **Pace.** A candidate's round stalls: it skips it, so that candidates
//!   run at different paces, and messages take any number of a member's
//!   rounds to arrive.
//! - **Membership.** A voter learns a candidate's current incarnation from
//!   every message it gets from it, as from the link's handshake. Wrong
//!   verdicts are faults: a voter told that a live holder of record is dead
//!   (an accusation), and a holder told that it is suspected.
//! - **Crashes.** Between rounds, a voter can crash, keeping only its
//!   [`VoterDurable`], and come back through [`HoldVoter::from_durable`]; a
//!   candidate can crash and start again at once in a new incarnation.
//!   With [`HoldModel::amnesia`], a crashed voter may instead come back
//!   without its state, as a worker whose disk was lost, in a new
//!   incarnation: it answers every request with `recovering` while it
//!   recovers ([`VoterRecovery`]) from the other voters, which record the
//!   recovery and name it in every reply from then on; each candidate
//!   takes in the voter's incarnation and those recoveries before the
//!   reply ([`HoldCandidate::lifetime_of`]).
//! - **Faults.** Every loss, postponement, duplicate, stall, wrong verdict
//!   and crash counts against one budget, [`HoldModel::faults`]: the model
//!   explores every placement of up to that many faults, of any kind, at
//!   any point (at most one of them a crash). Without faults, a run has one
//!   schedule.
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

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    Certificate, Fence, FenceRefusal, HoldCandidate, HoldConfig, HoldEvent, HoldRequest, HoldVoter,
    Holder, Instance, Output, PeerMessage, Proof, RecoveryAnswer, SignedReply, SinkFence,
    StopReason, Verdict, VoteSeal, VoterDurable, VoterRecovery, VoterSet, next_token, recovering,
};
use stateright::{Fairness, Model, Property};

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

/// The messages in flight: a set in one fixed order (by a hash that is the
/// same in every run), each marked if postponed to the next round.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Net(Vec<(u64, Envelope, bool)>);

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

    pub(crate) fn insert(&mut self, e: Envelope) {
        if let Err(i) = self.find(&e) {
            self.0.insert(i, (Self::key(&e), e, false));
        }
    }

    pub(crate) fn remove(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0.remove(i);
        }
    }

    fn postpone(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0[i].2 = true;
        }
    }

    /// The next message to handle in this round.
    fn next(&self) -> Option<&Envelope> {
        self.0
            .iter()
            .find(|(_, _, later)| !later)
            .map(|(_, e, _)| e)
    }

    /// Every message in flight.
    pub(crate) fn all(&self) -> impl Iterator<Item = &Envelope> {
        self.0.iter().map(|(_, e, _)| e)
    }

    fn new_round(&mut self) {
        for entry in &mut self.0 {
            entry.2 = false;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Voter {
    Up(HoldVoter),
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
    /// Acquired or confirmed the hold while calm, and has not stopped
    /// since.
    fresh: bool,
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
}

impl HoldModel {
    /// Three voters and two candidates; a rank waits one round per place
    /// and a failed attempt two more, requests go out again every round
    /// and are given up after three, the holder confirms every two rounds
    /// and stops after six without a confirm; faults during the first
    /// `calm_by` rounds, at most `faults` of them; a run of `calm_by + 14`
    /// rounds.
    pub fn new(calm_by: u64, faults: u8) -> Self {
        let config = HoldConfig::new([1, 2, 3])
            .map(|c| {
                c.with_scheme(MODEL)
                    .with_step(1)
                    .with_retry(2)
                    .with_resend(1)
                    .with_renew(3)
            })
            .and_then(|c| c.with_confirm(2, 6))
            .expect("valid hold rounds");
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
                p.verify(MODEL) && self.liar.is_some_and(|l| p.liar() == ModelKey(l).public())
            })
    }

    /// The voters.
    pub fn voters(&self) -> &[WorkerId] {
        self.config.voters()
    }

    fn voter_index(&self, id: WorkerId) -> Option<usize> {
        self.voters().iter().position(|&v| v == id)
    }

    fn candidate_index(&self, id: WorkerId) -> Option<usize> {
        self.candidates.iter().position(|&c| c == id)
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
            fresh: false,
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
                Output::Request(to, r) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Request(r),
                }),
                Output::Peer(to, m) => w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Peer(m),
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
                    c.fresh = w.calm;
                    // A grant made while calm, on true verdicts, ends an
                    // accusation; one made before calm may already be
                    // superseded by it.
                    if w.calm && w.calm_from.is_none_or(|from| token > from) {
                        c.accused = false;
                    }
                }
                Output::Event(HoldEvent::Confirmed { .. }) => {
                    w.candidates[i].fresh |= w.calm;
                }
                Output::Event(HoldEvent::Stopped { reason, .. }) => {
                    let newest = w.version;
                    let c = &mut w.candidates[i];
                    let fresh = std::mem::take(&mut c.fresh);
                    let lost = match reason {
                        StopReason::Superseded | StopReason::Suspected => !c.accused,
                        // A holder behind the newest write may have been
                        // granted by a quorum that missed the write: it
                        // stops once a voter that saw it says so, as it
                        // must.
                        StopReason::Behind => !c.accused && c.candidate.version() >= newest,
                        StopReason::Unconfirmed => fresh,
                        StopReason::Released | StopReason::HandingOver { .. } => false,
                    };
                    w.lost |= w.calm && lost;
                }
                Output::Event(
                    HoldEvent::HandedOver { .. }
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
                let reply = match &mut w.voters[v] {
                    Voter::Down(_) => return,
                    Voter::Recovering(_) => recovering(&request),
                    Voter::Up(voter) => {
                        // The link names the sender's lifetime.
                        voter.lifetime(from, incarnation);
                        if self.liar == Some(to) {
                            lie(from, incarnation, &request)
                        } else {
                            let (at, faults) = (self.config.instance(), self.config.faults());
                            let voters = self.config.voters();
                            let proven = request.proves(from, at, voters, &[], faults, MODEL);
                            answer(self.mutant, voter, from, &request, proven)
                        }
                    }
                };
                if w.recovered.contains(&to)
                    && matches!(reply, noxerve_replication::hold::HoldReply::Granted { .. })
                {
                    w.recovered_voted = true;
                }
                let signed = SignedReply::sign(reply, from, &Instance::default(), 0, &ModelKey(to));
                let recorded = w.recorded[v].iter().map(|(&w, &i)| (w, i)).collect();
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Reply(signed, w.lives[v], recorded),
                });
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
                    w.voters[v] =
                        Voter::Up(HoldVoter::from_durable(done.durable).with_moving(done.moving));
                    w.recorded[v].extend(done.recorded);
                    w.recovered.insert(to);
                }
            }
            Msg::Reply(reply, life, recovered) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                if self.mutant != Mutant::UnfencedRecovery {
                    w.candidates[c]
                        .candidate
                        .lifetime_of(from, life, &recovered);
                }
                let out = w.candidates[c].candidate.handle(from, reply);
                self.outputs(w, c, out);
            }
            Msg::Peer(m) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                let sent = match &m {
                    PeerMessage::TakeOver { version, .. } => Some(*version),
                    PeerMessage::Back { .. } => None,
                };
                let before = w.candidates[c].candidate.holding();
                let m = match (self.mutant, m) {
                    (
                        Mutant::BlindHandover,
                        PeerMessage::TakeOver {
                            token,
                            certificate,
                            back,
                            ..
                        },
                    ) => PeerMessage::TakeOver {
                        token,
                        certificate,
                        version: 0,
                        back,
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

    fn new_round(&self, w: &mut World) {
        w.round += 1;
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
                .map(|_| Voter::Up(HoldVoter::new()))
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
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        let faulty = !w.calm && w.faults > 0;
        // Within a round: the next message, then the next candidate's round.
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
        actions.push(Action::Calm);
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

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Round => self.new_round(&mut w),
            Action::Calm => {
                self.new_round(&mut w);
                w.calm = true;
                w.calm_from = w.voters.iter().map(|v| v.durable().highest).max();
                // Membership is right from now on: every voter is up and
                // knows every candidate alive, in its current lifetime.
                for (voter, life) in w.voters.iter_mut().zip(&mut w.lives) {
                    if let Voter::Down(d) = voter {
                        *voter = Voter::Up(HoldVoter::from_durable(d.clone()));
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
            }
            Action::Tick(id) => {
                let c = self.candidate_index(id)?;
                w.candidates[c].ticked = true;
                let out = w.candidates[c].candidate.tick();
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
            }
            Action::Suspect(id) => {
                w.faults -= 1;
                let c = self.candidate_index(id)?;
                let out = w.candidates[c].candidate.suspected();
                self.outputs(&mut w, c, out);
            }
            Action::Crash(id) => {
                w.faults -= 1;
                w.crashed = true;
                if let Some(v) = self.voter_index(id) {
                    let d = w.voters[v].durable();
                    w.voters[v] = Voter::Down(d);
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
                }
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                let d = w.voters[v].durable();
                w.voters[v] = Voter::Up(HoldVoter::from_durable(d));
                w.lives[v] += 1;
            }
            Action::RestartLost(id) => {
                let v = self.voter_index(id)?;
                w.lives[v] += 1;
                w.recorded[v].clear();
                if self.mutant == Mutant::AmnesicVoter {
                    w.voters[v] = Voter::Up(HoldVoter::new());
                } else {
                    let set = self.voters();
                    let faults = self.config.faults();
                    let (recovery, ask) = VoterRecovery::start(id, set.to_vec(), set, faults, 1);
                    w.voters[v] = Voter::Recovering(recovery);
                    self.ask(&mut w, v, ask);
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
            Action::Write(id) => {
                w.wrote = true;
                let c = &mut w.candidates[self.candidate_index(id)?];
                let version = c.candidate.version() + 1;
                c.candidate.set_version(version);
                w.version = w.version.max(version);
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("the sink never takes an older token", |_, w: &World| {
                !w.sink_regressed
            }),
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
                    |m: &Self, w: &World| w.calm && w.round + ACQUIRE <= m.horizon,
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
