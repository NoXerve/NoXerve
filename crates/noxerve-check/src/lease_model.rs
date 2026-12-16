//! A Stateright model of the lease over the real [`LeaseVoter`] and
//! [`LeaseCandidate`].
//!
//! # What is modelled
//!
//! - **Actors.** Each voter and candidate is the real state machine plus its
//!   clock. A voter answers requests through [`answer`]; a candidate takes
//!   replies, peer messages and timer calls. The holder's effects go to a
//!   real [`SinkFence`].
//! - **True time.** A global time in ticks, advanced by the `Tick` action.
//!   No member reads it. Each member's clock reads `rate × time` local units,
//!   with its own constant rate: [`Clocks`] lists the rate assignments
//!   explored. The unit is chosen so that readings are exact integers.
//! - **Network.** Within a tick, the messages in flight are handled one at a
//!   time in a fixed order. Each one, when its turn comes, is delivered, or
//!   postponed to a later tick, or lost, or delivered with a copy left in
//!   flight. Postponing delays and so reorders messages.
//! - **Timers.** A due timer of a candidate fires, or stalls until the next
//!   tick (a process pause, or a late timer).
//! - **Crashes.** Between ticks, a voter can crash, keeping only its
//!   [`VoterDurable`], and come back through [`LeaseVoter::recover`] at a
//!   new boot; a candidate can crash and start again at a new boot.
//! - **Faults.** Every loss, postponement, duplicate, stall and crash
//!   counts against one budget, [`LeaseModel::faults`]: the model explores
//!   every placement of up to that many faults, of any kind, at any point
//!   (at most one of them a crash). Without faults, a run has one schedule.
//! - **Calm.** Faults are allowed until some tick, at the latest
//!   [`LeaseModel::calm_by`]; the `Calm` action ends them. From then on
//!   nothing is lost, postponed, duplicated, stalled or crashed, crashed
//!   voters are back, and every message is delivered within its tick.
//!
//! A holder sends one effect to the sink, between ticks, early in each
//! tenure.
//!
//! # Properties
//!
//! - always: at most one candidate holds the lease at any true instant;
//! - always: each tenure's token is newer than every earlier tenure's;
//! - always: the sink never takes a token older than one it took before;
//! - leads to: once calm, some candidate holds the lease;
//! - leads to: once calm, a holder keeps the lease to the end of the run
//!   unless it gives it up: no holder stops as superseded, and none that
//!   acquired or renewed while calm stops as expired;
//! - sometimes: a second tenure begins (the model is not vacuous).
//!
//! A holder can only stop at a tick or on a message, and every tenure
//! starts on a message, so checking every state checks every true instant.

use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::lease::{
    BootId, Instant, LeaseCandidate, LeaseConfig, LeaseEvent, LeaseReply, LeaseRequest, LeaseVoter,
    Output, PeerMessage, SinkFence, StopReason, VoterDurable,
};
use stateright::{Fairness, Model, Property};

use crate::{Mutant, answer};

/// The member that takes the holders' effects.
pub const SINK: WorkerId = 0;

/// Local clock units per tick at the nominal rate.
pub const PER_TICK: u64 = 10;

/// Ticks enough to acquire the lease from any state once calm: a stale
/// promise runs out (a lease), then a retry, a pre-vote and a grant.
const ACQUIRE: u64 = 7;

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
/// same in every run), each marked if postponed to the next tick.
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

    /// The next message to handle in this tick.
    fn next(&self) -> Option<&Envelope> {
        self.0
            .iter()
            .find(|(_, _, later)| !later)
            .map(|(_, e, _)| e)
    }

    fn new_tick(&mut self) {
        for entry in &mut self.0 {
            entry.2 = false;
        }
    }
}

/// Clock rates, in local units per tick, of the voters and candidates, in
/// the order of [`LeaseModel::voters`] and [`LeaseModel::candidates`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Clocks {
    /// One rate per voter.
    pub voters: Vec<u64>,
    /// One rate per candidate.
    pub candidates: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Voter {
    Up(LeaseVoter),
    Down(VoterDurable),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VoterNode {
    boot: BootId,
    rate: u64,
    voter: Voter,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CandidateNode {
    boot: BootId,
    rate: u64,
    candidate: LeaseCandidate,
    /// Its timer stalls until the next tick.
    stalled: bool,
    /// Acquired or renewed the lease while calm, and has not stopped since.
    fresh: bool,
    /// The token it last sent an effect under.
    acted: Option<Stamp>,
}

impl CandidateNode {
    fn now(&self, time: u64) -> Instant {
        Instant::new(self.boot, self.rate * time)
    }

    fn holding(&self, time: u64) -> Option<Stamp> {
        self.candidate.holding(self.now(time))
    }

    fn due(&self, time: u64) -> bool {
        !self.stalled && self.candidate.next_wake().at <= self.rate * time
    }
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    /// True time, in ticks.
    pub time: u64,
    /// Faults have ended.
    pub calm: bool,
    voters: Vec<VoterNode>,
    candidates: Vec<CandidateNode>,
    net: Net,
    sink: SinkFence<Stamp>,
    faults: u8,
    crashed: bool,
    /// The newest token of any tenure so far.
    pub newest: Option<Stamp>,
    /// A tenure began under a token not newer than an earlier tenure's.
    pub regressed: bool,
    /// The sink took a token older than one it took before.
    pub sink_regressed: bool,
    /// While calm, a holder lost the lease without giving it up, and with
    /// no newer token on any voter.
    pub lost: bool,
    /// While calm, a holder stopped because a voter outside its majority
    /// voted for a newer token in an attempt that could not win.
    pub stopped_by_rival: bool,
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// True time advances by one tick.
    Tick,
    /// True time advances by one tick, and faults end.
    Calm,
    /// The next message is delivered.
    Deliver(Envelope),
    /// The next message waits for a later tick.
    Postpone(Envelope),
    /// The next message is delivered, and a copy stays in flight.
    Duplicate(Envelope),
    /// The next message is lost.
    Lose(Envelope),
    /// A candidate's due timer fires.
    Timer(WorkerId),
    /// A candidate's due timer waits for the next tick.
    Stall(WorkerId),
    /// The holder sends an effect to the sink.
    Act(WorkerId),
    /// A member crashes. A candidate starts again at once.
    Crash(WorkerId),
    /// A crashed voter starts again.
    Restart(WorkerId),
}

/// The lease model: the configuration, the clocks explored, the bounds and
/// the fault budgets.
#[derive(Clone, Debug)]
pub struct LeaseModel {
    /// The lease's voters and timing, in local units.
    pub config: LeaseConfig,
    /// The candidates, best rank first.
    pub candidates: Vec<WorkerId>,
    /// The clock-rate assignments explored, one initial state each.
    pub clocks: Vec<Clocks>,
    /// Faults end at this tick at the latest.
    pub calm_by: u64,
    /// The run ends at this tick.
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
    /// Three voters and two candidates; a lease of four ticks of which the
    /// holder uses three, renewed every two; faults during the first
    /// `calm_by` ticks, at most `faults` of them; a run of `calm_by + 12`
    /// ticks. Clocks run at the nominal rate or `rho` local
    /// units per tick off it (`±10%` for `rho = 1`), in the assignments most
    /// likely to break the lease: the voters' fast and one candidate's slow.
    pub fn new(calm_by: u64, faults: u8, rho: u64) -> Self {
        let n = PER_TICK;
        let config = LeaseConfig::new([1, 2, 3], 4 * n, n)
            .and_then(|c| c.with_step(n).with_renew_every(2 * n))
            .map(|c| c.with_retry(2 * n).with_resend(2 * n))
            .expect("valid lease timing");
        let (slow, fast) = (n - rho, n + rho);
        Self {
            config,
            candidates: vec![10, 11],
            clocks: vec![
                Clocks {
                    voters: vec![n; 3],
                    candidates: vec![n; 2],
                },
                Clocks {
                    voters: vec![fast; 3],
                    candidates: vec![slow, fast],
                },
                Clocks {
                    voters: vec![fast; 3],
                    candidates: vec![fast, slow],
                },
            ],
            calm_by,
            horizon: calm_by + 12,
            faults,
            mutant: Mutant::None,
            liveness: true,
        }
    }

    /// The largest clock-rate error the lease's timing allows, in local
    /// units per tick.
    pub fn rho_bound(&self) -> f64 {
        self.config.max_drift_ppm() as f64 / 1e6 * PER_TICK as f64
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

    fn new_candidate(&self, i: usize, now: Instant) -> LeaseCandidate {
        LeaseCandidate::new(self.candidates[i], self.config.clone(), i as u32, 1, now)
    }

    /// The candidates holding the lease in `w`, with their tokens.
    pub fn holders(&self, w: &World) -> Vec<(WorkerId, Stamp)> {
        w.candidates
            .iter()
            .zip(&self.candidates)
            .filter_map(|(c, &id)| Some((id, c.holding(w.time)?)))
            .collect()
    }

    /// One line about `w`: time, voters and candidates.
    pub fn describe(&self, w: &World) -> String {
        let mut out = format!("t={}{}", w.time, if w.calm { " calm" } else { "" });
        for (v, id) in w.voters.iter().zip(self.voters()) {
            let d = match &v.voter {
                Voter::Up(voter) => voter.durable(),
                Voter::Down(d) => *d,
            };
            let up = if matches!(v.voter, Voter::Up(_)) {
                ""
            } else {
                " down"
            };
            out += &format!(
                " | v{id}{up} {}.{}->{:?}",
                d.highest.epoch, d.highest.sequence, d.holder
            );
        }
        for (c, id) in w.candidates.iter().zip(&self.candidates) {
            let h = c
                .holding(w.time)
                .map(|t| format!("{}.{}", t.epoch, t.sequence));
            out += &format!(" | c{id} holds {h:?}");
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
            a => format!("{a:?}"),
        }
    }

    /// Carries out what candidate `i` asked for.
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
                Output::Event(LeaseEvent::Acquired { token, .. }) => {
                    if w.newest.is_some_and(|n| token <= n) {
                        w.regressed = true;
                    }
                    w.newest = w.newest.max(Some(token));
                    w.candidates[i].fresh = w.calm;
                }
                Output::Event(LeaseEvent::Renewed { .. }) => {
                    w.candidates[i].fresh |= w.calm;
                }
                Output::Event(LeaseEvent::Stopped { token, reason }) => {
                    let fresh = std::mem::take(&mut w.candidates[i].fresh);
                    let newer = w.voters.iter().any(|v| match &v.voter {
                        Voter::Up(voter) => voter.durable().highest > token,
                        Voter::Down(d) => d.highest > token,
                    });
                    match reason {
                        StopReason::Superseded if w.calm && newer => w.stopped_by_rival = true,
                        StopReason::Superseded if w.calm => w.lost = true,
                        StopReason::Expired if fresh => w.lost = true,
                        _ => {}
                    }
                }
                Output::Event(LeaseEvent::HandedOver { .. }) => {}
            }
        }
    }

    fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(request) => {
                let Some(v) = self.voter_index(to) else {
                    return;
                };
                let node = &mut w.voters[v];
                let now = Instant::new(node.boot, node.rate * w.time);
                let Voter::Up(voter) = &mut node.voter else {
                    return;
                };
                let reply = answer(self.mutant, voter, from, request, now);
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
                let now = w.candidates[c].now(w.time);
                let out = w.candidates[c].candidate.handle(from, reply, now);
                self.outputs(w, c, out);
            }
            Msg::Peer(m) => {
                let Some(c) = self.candidate_index(to) else {
                    return;
                };
                let now = w.candidates[c].now(w.time);
                let out = w.candidates[c].candidate.handle_peer(from, m, now);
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

    fn restart_voter(&self, w: &mut World, v: usize) {
        let node = &mut w.voters[v];
        if let Voter::Down(durable) = node.voter {
            node.boot += 1;
            let now = Instant::new(node.boot, node.rate * w.time);
            node.voter = Voter::Up(LeaseVoter::recover(self.config.lease(), durable, now));
        }
    }

    fn tick(&self, w: &mut World) {
        w.time += 1;
        w.net.new_tick();
        for c in &mut w.candidates {
            c.stalled = false;
        }
    }
}

impl Model for LeaseModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let start = Instant::new(0, 0);
        self.clocks
            .iter()
            .map(|clocks| World {
                time: 0,
                calm: false,
                voters: clocks
                    .voters
                    .iter()
                    .map(|&rate| VoterNode {
                        boot: 0,
                        rate,
                        voter: Voter::Up(LeaseVoter::new(self.config.lease(), start)),
                    })
                    .collect(),
                candidates: clocks
                    .candidates
                    .iter()
                    .enumerate()
                    .map(|(i, &rate)| CandidateNode {
                        boot: 0,
                        rate,
                        candidate: self.new_candidate(i, start),
                        stalled: false,
                        fresh: false,
                        acted: None,
                    })
                    .collect(),
                net: Net::default(),
                sink: SinkFence::new(),
                faults: self.faults,
                crashed: false,
                newest: None,
                regressed: false,
                sink_regressed: false,
                lost: false,
                stopped_by_rival: false,
            })
            .collect()
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        // Within a tick: the next message, then the next due timer.
        if let Some(e) = w.net.next() {
            actions.push(Action::Deliver(e.clone()));
            if !w.calm && w.faults > 0 {
                actions.push(Action::Postpone(e.clone()));
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
            }
            return;
        }
        if let Some(c) = w.candidates.iter().position(|c| c.due(w.time)) {
            actions.push(Action::Timer(self.candidates[c]));
            if !w.calm && w.faults > 0 {
                actions.push(Action::Stall(self.candidates[c]));
            }
            return;
        }
        // Between ticks.
        if w.calm {
            if w.time < self.horizon {
                actions.push(Action::Tick);
            }
            return;
        }
        // One effect per tenure is enough to check the fence.
        let acting = w
            .candidates
            .iter()
            .zip(&self.candidates)
            .find(|(c, _)| c.holding(w.time).is_some_and(|t| c.acted != Some(t)));
        if let Some((_, &id)) = acting {
            actions.push(Action::Act(id));
            return;
        }
        if w.time < self.calm_by {
            actions.push(Action::Tick);
        }
        actions.push(Action::Calm);
        let crash = w.faults > 0 && !w.crashed;
        for (v, &id) in w.voters.iter().zip(self.voters()) {
            match v.voter {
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
            Action::Tick => self.tick(&mut w),
            Action::Calm => {
                self.tick(&mut w);
                w.calm = true;
                for v in 0..w.voters.len() {
                    self.restart_voter(&mut w, v);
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
            Action::Timer(id) => {
                let c = self.candidate_index(id)?;
                let now = w.candidates[c].now(w.time);
                let out = w.candidates[c].candidate.tick(now);
                self.outputs(&mut w, c, out);
            }
            Action::Stall(id) => {
                w.faults -= 1;
                w.candidates[self.candidate_index(id)?].stalled = true;
            }
            Action::Act(id) => {
                let c = self.candidate_index(id)?;
                let token = w.candidates[c].holding(w.time)?;
                w.candidates[c].acted = Some(token);
                w.net.insert(Envelope {
                    from: id,
                    to: SINK,
                    msg: Msg::Effect(token),
                });
            }
            Action::Crash(id) => {
                w.faults -= 1;
                w.crashed = true;
                if let Some(v) = self.voter_index(id) {
                    let node = &mut w.voters[v];
                    if let Voter::Up(voter) = &node.voter {
                        node.voter = Voter::Down(voter.durable());
                    }
                } else {
                    let c = self.candidate_index(id)?;
                    let node = &mut w.candidates[c];
                    node.boot += 1;
                    node.fresh = false;
                    let now = node.now(w.time);
                    node.candidate = self.new_candidate(c, now);
                }
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                self.restart_voter(&mut w, v);
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("one holder at a time", |m: &Self, w: &World| {
                m.holders(w).len() <= 1
            }),
            Property::always("tokens grow from tenure to tenure", |_, w: &World| {
                !w.regressed
            }),
            Property::always("the sink never takes an older token", |_, w: &World| {
                !w.sink_regressed
            }),
            Property::sometimes("a second tenure", |_, w: &World| {
                w.newest.is_some_and(|t| t.sequence >= 2)
            }),
            // An open finding: a holder stops at once when a voter has voted
            // for a newer token, even one from a rival's attempt that could
            // not win while the holder's majority keeps renewing it.
            Property::sometimes(
                "a failed rival attempt stops a calm holder",
                |_, w: &World| w.stopped_by_rival,
            ),
        ];
        if self.liveness {
            properties.extend([
                // From any calm moment that leaves time to acquire the
                // lease: a holder may stop, but another follows.
                Property::leads_to(
                    "calm leads to a holder",
                    |m: &Self, w: &World| w.calm && w.time + ACQUIRE <= m.horizon,
                    |m: &Self, w: &World| !m.holders(w).is_empty(),
                ),
                Property::leads_to(
                    "a holder keeps the lease while calm",
                    |m: &Self, w: &World| w.calm && !m.holders(w).is_empty(),
                    |m: &Self, w: &World| w.time == m.horizon && !w.lost,
                ),
            ]);
        }
        properties
    }

    fn fairness(&self) -> Vec<Fairness<Self>> {
        // Time passes, and calm comes.
        vec![Fairness::weak(|_, a| {
            matches!(a, Action::Tick | Action::Calm)
        })]
    }
}
