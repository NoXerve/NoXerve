//! A Stateright model of the lease over the real [`LeaseVoter`] and
//! [`LeaseCandidate`].
//!
//! # What is modelled
//!
//! - **Actors.** Each voter and candidate is the real state machine. A
//!   voter answers requests through [`answer`]; a candidate takes replies,
//!   peer messages and its own rounds. The holder's effects go to a real
//!   [`SinkFence`].
//! - **Rounds.** The model advances in rounds. In each round, the messages
//!   in flight are handled one at a time in a fixed order, then every
//!   candidate takes one round ([`LeaseCandidate::tick`]), in order. No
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
//!   [`VoterDurable`], and come back through [`LeaseVoter::from_durable`]; a
//!   candidate can crash and start again at once in a new incarnation.
//! - **Faults.** Every loss, postponement, duplicate, stall, wrong verdict
//!   and crash counts against one budget, [`LeaseModel::faults`]: the model
//!   explores every placement of up to that many faults, of any kind, at
//!   any point (at most one of them a crash). Without faults, a run has one
//!   schedule.
//! - **Calm.** Faults are allowed until some round, at the latest
//!   [`LeaseModel::calm_by`]; the `Calm` action ends them. Crashed voters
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
//! - always: each epoch is acquired by one candidate at most;
//! - always: a tenure's epoch is newer than that of every tenure that began
//!   before its holder started the attempt;
//! - always: the sink never takes a token older than one it took before;
//! - leads to: once calm, some candidate holds the lease;
//! - leads to: once calm, no holder is superseded unless a voter declared
//!   it dead before calm and its epoch was granted before calm too, and
//!   none that acquired or confirmed while calm stops for want of a
//!   confirm;
//! - sometimes: a second tenure begins (the model is not vacuous).
//!
//! Nothing here asks that two candidates never hold at once: a holder that
//! has not yet learned of a newer epoch still holds in its own eyes, and
//! the sink's fence is what stops its effects.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::lease::{
    LeaseCandidate, LeaseConfig, LeaseEvent, LeaseReply, LeaseRequest, LeaseVoter, Output,
    PeerMessage, SinkFence, StopReason, Verdict, VoterDurable,
};
use stateright::{Fairness, Model, Property};

use crate::{Mutant, answer};

/// The member that takes the holders' effects.
pub const SINK: WorkerId = 0;

/// Rounds enough to acquire the lease from any state once calm: a release
/// under way runs out, the wait after it, and an attempt that a stray grant
/// holds up, with the wait after that.
const ACQUIRE: u64 = 10;

/// A message in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a candidate to a voter.
    Request(LeaseRequest),
    /// From a voter to a candidate.
    Reply(LeaseReply),
    /// Between candidates.
    Peer(PeerMessage),
    /// An effect of the holder of this token, to the sink.
    Effect(Stamp),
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

    fn new_round(&mut self) {
        for entry in &mut self.0 {
            entry.2 = false;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Voter {
    Up(LeaseVoter),
    Down(VoterDurable),
}

impl Voter {
    fn durable(&self) -> VoterDurable {
        match self {
            Self::Up(v) => v.durable(),
            Self::Down(d) => *d,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateNode {
    incarnation: u64,
    candidate: LeaseCandidate,
    /// It has taken (or skipped) its round in this model round.
    ticked: bool,
    /// Acquired or confirmed the lease while calm, and has not stopped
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

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    /// Rounds so far.
    pub round: u64,
    /// Faults have ended.
    pub calm: bool,
    voters: Vec<Voter>,
    candidates: Vec<CandidateNode>,
    net: Net,
    sink: SinkFence<Stamp>,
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
    /// While calm, a holder lost the lease without giving it up or being
    /// declared dead.
    pub lost: bool,
    /// The newest token any voter had granted when calm began: a newer one
    /// was granted while calm.
    pub calm_from: Option<Stamp>,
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
    /// A crashed voter starts again.
    Restart(WorkerId),
}

/// The lease model: the configuration, the bounds and the fault budget.
#[derive(Clone, Debug)]
pub struct LeaseModel {
    /// The lease's voters and round counts.
    pub config: LeaseConfig,
    /// The candidates, best rank first.
    pub candidates: Vec<WorkerId>,
    /// Faults end at this round at the latest.
    pub calm_by: u64,
    /// The run ends at this round.
    pub horizon: u64,
    /// Faults of any kind per run.
    pub faults: u8,
    /// A planted bug, or none.
    pub mutant: Mutant,
    /// Also check the liveness properties, which take a search of their
    /// own.
    pub liveness: bool,
}

impl LeaseModel {
    /// Three voters and two candidates; a rank waits one round per place
    /// and a failed attempt two more, requests go out again every round
    /// and are given up after three, the holder confirms every two rounds
    /// and stops after six without a confirm; faults during the first
    /// `calm_by` rounds, at most `faults` of them; a run of `calm_by + 14`
    /// rounds.
    pub fn new(calm_by: u64, faults: u8) -> Self {
        let config = LeaseConfig::new([1, 2, 3])
            .map(|c| c.with_step(1).with_retry(2).with_resend(1).with_attempt(3))
            .and_then(|c| c.with_confirm(2, 6))
            .expect("valid lease rounds");
        Self {
            config,
            candidates: vec![10, 11],
            calm_by,
            horizon: calm_by + ACQUIRE + 4,
            faults,
            mutant: Mutant::None,
            liveness: true,
        }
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
            candidate: LeaseCandidate::new(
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

    /// The candidates that hold the lease in their own eyes, with their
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
            let up = if matches!(v, Voter::Up(_)) {
                ""
            } else {
                " down"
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
            Action::Stall(_) | Action::Accuse(..) | Action::Suspect(_) | Action::Crash(_) => {
                format!("{a:?}").to_uppercase()
            }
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
                Output::Event(LeaseEvent::Acquired { token }) => {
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
                Output::Event(LeaseEvent::Confirmed { .. }) => {
                    w.candidates[i].fresh |= w.calm;
                }
                Output::Event(LeaseEvent::Stopped { reason, .. }) => {
                    let c = &mut w.candidates[i];
                    let fresh = std::mem::take(&mut c.fresh);
                    let lost = match reason {
                        StopReason::Superseded | StopReason::Behind | StopReason::Suspected => {
                            !c.accused
                        }
                        StopReason::Unconfirmed => fresh,
                        StopReason::Released | StopReason::HandingOver { .. } => false,
                    };
                    w.lost |= w.calm && lost;
                }
                Output::Event(LeaseEvent::HandedOver { .. } | LeaseEvent::Released { .. }) => {}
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
                let Voter::Up(voter) = &mut w.voters[v] else {
                    return;
                };
                // The link names the sender's lifetime.
                voter.lifetime(from, incarnation);
                let reply = answer(self.mutant, voter, from, &request);
                w.net.insert(Envelope {
                    from: to,
                    to: from,
                    msg: Msg::Reply(reply),
                });
            }
            Msg::Reply(reply) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                let out = w.candidates[c].candidate.handle(from, reply);
                self.outputs(w, c, out);
            }
            Msg::Peer(m) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                let out = w.candidates[c].candidate.handle_peer(from, m);
                self.outputs(w, c, out);
            }
            Msg::Effect(token) => {
                let before = w.sink.newest();
                if w.sink.accept(token, token).is_ok() && before.is_some_and(|b| token < b) {
                    w.sink_regressed = true;
                }
            }
        }
    }

    fn new_round(&self, w: &mut World) {
        w.round += 1;
        w.net.new_round();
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

impl Model for LeaseModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        vec![World {
            round: 0,
            calm: false,
            voters: self
                .voters()
                .iter()
                .map(|_| Voter::Up(LeaseVoter::new()))
                .collect(),
            candidates: (0..self.candidates.len())
                .map(|i| self.new_candidate(i, 1))
                .collect(),
            net: Net::default(),
            sink: SinkFence::new(),
            faults: self.faults,
            crashed: false,
            epochs: BTreeSet::new(),
            newest: None,
            shared: false,
            regressed: false,
            sink_regressed: false,
            lost: false,
            calm_from: None,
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
                Voter::Up(_) => {}
                Voter::Down(_) => actions.push(Action::Restart(id)),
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
                for voter in &mut w.voters {
                    if let Voter::Down(d) = voter {
                        *voter = Voter::Up(LeaseVoter::from_durable(*d));
                    }
                    let Voter::Up(voter) = voter else {
                        unreachable!()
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
                w.candidates[c].acted = Some(token);
                w.net.insert(Envelope {
                    from: id,
                    to: SINK,
                    msg: Msg::Effect(token),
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
                    w.candidates[c] = CandidateNode {
                        ticked,
                        accused,
                        ..self.new_candidate(c, incarnation)
                    };
                }
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                let d = w.voters[v].durable();
                w.voters[v] = Voter::Up(LeaseVoter::from_durable(d));
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("each epoch has one holder", |_, w: &World| !w.shared),
            Property::always("epochs grow from tenure to tenure", |_, w: &World| {
                !w.regressed
            }),
            Property::always("the sink never takes an older token", |_, w: &World| {
                !w.sink_regressed
            }),
            Property::sometimes("a second tenure", |_, w: &World| w.epochs.len() >= 2),
        ];
        if self.liveness {
            properties.extend([
                // From any calm moment that leaves rounds to acquire the
                // lease: a holder may stop, but another follows.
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
