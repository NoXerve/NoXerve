//! A Stateright model of candidates that wait for a hold, over the real
//! [`HoldCandidate`] and [`HoldVoter`]: who gets the hold once it is free,
//! while some candidates reach only some voters.
//!
//! # What is modelled
//!
//! - **Members.** Three voters, and three candidates that want the hold,
//!   10, 20 and 30, in that order of rank. Member 9 holds the hold at
//!   first, granted by every voter, and is dead: each voter learns it on
//!   its own, at any moment ([`HoldVoter::verdict`]).
//! - **Links.** The links among all six members are up or cut, by a
//!   graph that holds from the start ([`WaitsModel::links`]): the links
//!   stop changing at once. A hold message goes over a direct link or
//!   through one member that links to both ends, as the runtime's relays
//!   carry it ([`WaitsModel::reaches`]). A request that no way takes
//!   arrives nowhere, and the candidate's links say so
//!   ([`HoldCandidate::unreachable`]); a `back` that no way takes is
//!   lost, and its sender hears so ([`HoldCandidate::back_lost`]).
//!   Membership has told each candidate which voters are out of its
//!   reach ([`HoldCandidate::voters_out_of_reach`]). The model is
//!   optimistic about relays: it counts every path within two relays,
//!   while the runtime tries a few relays at each step, in an order that
//!   may miss one that links to the destination.
//! - **Time.** There is none. Each link carries its messages in order, and
//!   the next message of any link may arrive next. A voter answers a waiting pre-vote ([`HoldVoter::due`]) after anything
//!   that changed it. Membership's heartbeat comes to each candidate
//!   [`WaitsModel::beats`] times, at any moment.
//! - **Ranks.** A candidate's rank is its place in its own view. Views
//!   that change may turn the ranks of 20 and 30 around, up to
//!   [`WaitsModel::reranks`] times, at any moment
//!   ([`HoldCandidate::set_rank`]); the voters' order stays.
//! - **Missed releases.** A voter may miss a release, as one that is down
//!   when it comes, up to [`WaitsModel::misses`] times: its link tells the
//!   candidate so, and the voter keeps the epoch for that candidate. The
//!   voter is back later, and the candidate hears so at any moment after
//!   ([`HoldCandidate::voter_back`]): a release round still under way asks
//!   it again, but one that ended with a quorum does not.
//! - **Probes.** A candidate may ask the voters whose keys it does not
//!   know for them, at any moment, up to [`WaitsModel::probes`] times
//!   ([`HoldCandidate::probe`]).
//! - **Late pre-votes.** A copy of a candidate's older pre-vote, sent over
//!   a link that closed, may come to a voter after the newer one, up to
//!   [`WaitsModel::lates`] times.
//! - **Links that open again.** The link from a candidate to a voter its
//!   request reached may close and open again, up to
//!   [`WaitsModel::reopens`] times: the candidate hears that the voter is
//!   back ([`HoldCandidate::voter_back`]), and only then that no way took
//!   that request ([`HoldCandidate::unreachable`]), a report that comes
//!   late.
//! - **Late grants.** The link that carries a candidate's grant to a voter
//!   may close with it, up to [`WaitsModel::delays`] times: the candidate
//!   hears that no way took it, and the grant still comes to the voter
//!   later, over a link that opened again: the candidate hears that the
//!   voter is back ([`HoldCandidate::voter_back`]), as the runtime tells it
//!   of every link that opens, at any moment after. The voter may then keep an epoch
//!   for a candidate whose attempt failed, newer than the one that a
//!   better-ranked candidate told it of.
//!
//! # Properties
//!
//! - leads to: once every voter knows the holder dead, if a candidate
//!   reaches a quorum of voters, a candidate gets the hold. Every step
//!   sends a message, or uses up one in flight or a budget, and the
//!   messages are bounded, so the model asserts that no run goes on for
//!   ever. Each run then ends in a state where nothing can happen, and the
//!   property is that every such end has a holder: a property of states,
//!   which the search checks as it goes, without keeping the graph that a
//!   search for cycles needs;
//! - always: the members send at most the allowance ([`WaitsModel::allowance`]) messages in a run;
//! - always: a candidate counts a voter out of reach on another member's
//!   word that its release found no way there (`unreleased`), or as its
//!   own claim found no way to the holder that voter named, only until the
//!   voter answers it without naming that member as holder;
//! - always: no two candidates hold at once;
//! - always: a voter names nobody while another member holds there;
//! - always: a voter names only a candidate that asked to wait, never one
//!   by its probe;
//! - always: a voter keeps the newest pre-vote of each candidate, waiting
//!   or named;
//! - sometimes: an older pre-vote comes late, a link opens again, and a
//!   grant comes late;
//! - sometimes: a candidate gets the hold;
//! - sometimes: a waiting candidate makes way for a better-ranked claim,
//!   and 20 and 30 make way for each other, across a turn of their ranks.
//!
//! The bug planted as `keeps-waiting` (crates/noxerve-check/plants.py)
//! takes the withdrawal rule away: a candidate asks and waits whatever its
//! reach, and never withdraws. One that reaches too few voters to win then
//! keeps the voters it reaches naming it, and with 10 reaching only voter
//! 1, and 20 and 30 voters 1 and 2, nobody ever has a quorum.
//! The bug `names-past-a-grant` keeps a voter naming a member after
//! another member came to hold there. The bug `makes-way-only-for-fresh`
//! makes a waiting candidate ignore a better-ranked claim on an epoch it
//! released already: a voter that missed that release then keeps it for
//! good, and with the voters split, nobody gets the hold. The bug
//! `probe-kept-waiting` keeps a probe waiting at the voter, which then
//! names a candidate that only asked for its key. The bug
//! `older-pre-vote-replaces` lets a late older pre-vote take the place of
//! the newer one: the candidate withdraws the old round, and would wait
//! at that voter for nothing. The bug `late-no-way-counts` takes a late
//! report that no way took a request at its word: the candidate counts the
//! voter, which answered or is back, out of reach, and with 10 the only
//! candidate that reaches a quorum, it never asks again.
//!
//! The rule that a voter that comes back while the candidate releases or
//! holds counts in reach again (planted as `reach-forgets-a-voter-back`)
//! is found only by its unit test: the model's links never change, so no
//! voter is out of reach for a while and then back.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{
    HoldCandidate, HoldConfig, HoldReply, HoldRequest, HoldVoter, Instance, Output, PeerMessage,
    Refusal, RoundId, SignedReply, Verdict,
};
use stateright::{Model, Property};

pub mod links;

use crate::hold_model::{Envelope, Msg};
use crate::{MODEL, ModelKey};

/// The holder at first, dead.
const DEAD: WorkerId = 9;

/// The candidates, best rank first.
pub const CANDIDATES: [WorkerId; 3] = [10, 20, 30];

/// The voters.
pub const VOTERS: [WorkerId; 3] = [1, 2, 3];

/// The messages that the members may send for each event of a run
/// ([`WaitsModel::allowance`]): after an event, each of the 3 candidates
/// may make one attempt more. An attempt sends at most 27 messages: a
/// pre-vote round of 3 requests, 3 answers, 3 second answers of voters it
/// waited at and 3 withdrawals; a grant round of 3 requests and 3 answers;
/// a release round of 3 and 3; a `back` to each of the 2 other candidates;
/// and one take-over. 3 × 27 = 81.
pub const PER_EVENT: u32 = 81;

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    voters: Vec<HoldVoter>,
    candidates: Vec<HoldCandidate>,
    /// The voters that know the holder dead.
    knows: BTreeSet<WorkerId>,
    /// Heartbeats left, per candidate.
    beats: Vec<u8>,
    /// The messages in flight, in order, by sender and receiver.
    links: BTreeMap<(WorkerId, WorkerId), VecDeque<Msg>>,
    /// Messages sent so far.
    pub sent: u32,
    /// Which candidates made way while they waited, and for whom: bit
    /// `3c + t` when candidate `c` made way for candidate `t`, both counted
    /// from 0.
    pub made_way: u16,
    /// Turns of the ranks of 20 and 30 left.
    reranks: u8,
    /// Releases that voters may still miss.
    misses: u8,
    /// What each candidate sent, by kind.
    pub by: [Count; 3],
    /// Answers of voters to a pre-vote that waited, to each candidate.
    pub second: [u8; 3],
    /// Probes left.
    probes: u8,
    /// Late pre-votes left.
    lates: u8,
    /// The rounds of the probes sent, by candidate.
    probed: BTreeSet<(WorkerId, RoundId)>,
    /// The newest pre-vote that is no probe, by candidate and voter, as
    /// it came; and the one before it, which may come again late. Kept
    /// only when pre-votes may come late.
    newest: BTreeMap<(WorkerId, WorkerId), HoldRequest>,
    older: BTreeMap<(WorkerId, WorkerId), HoldRequest>,
    /// Whether an older pre-vote came late.
    pub came_late: bool,
    /// The round of the last request that reached each voter, by
    /// candidate and voter. Kept only when links may open again.
    reached: BTreeMap<(WorkerId, WorkerId), RoundId>,
    /// Links that may still open again.
    reopens: u8,
    /// Whether a link opened again.
    pub reopened: bool,
    /// Grants held back on a link that closed, by candidate and voter:
    /// each comes to the voter later. Grants that may still be held back.
    delayed: BTreeMap<(WorkerId, WorkerId), HoldRequest>,
    delays: u8,
    /// Links that opened again, for a grant that came late or to a voter
    /// that missed a release, by candidate and voter, which the candidate
    /// has not heard of yet.
    opened: BTreeSet<(WorkerId, WorkerId)>,
    /// Holds taken so far: each time a candidate came to hold that did not
    /// hold before.
    pub holds: u8,
    /// Per candidate and voter, once the candidate heard that a release
    /// found no way to that voter, or its claim no way to the holder that
    /// voter named: `None` until the voter answers it after that, then the
    /// holder that the last answer named, if any.
    heard: BTreeMap<(WorkerId, WorkerId), Option<Option<WorkerId>>>,
    /// Whether a grant held back came.
    pub came_delayed: bool,
    /// A candidate sent a voter a pre-vote of a round that it had withdrawn
    /// there already, or an older one.
    pub late_pre_vote: bool,
}

/// What one candidate sent: rounds and requests of each kind (pre-vote,
/// grant, confirm, release), withdrawals, and messages to other members.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Count {
    /// Rounds begun, by kind.
    pub rounds: [u8; 4],
    /// Requests sent, by kind.
    pub requests: [u8; 4],
    /// Withdrawals.
    pub withdraws: u8,
    /// Messages to other members.
    pub peers: u8,
    /// The last round of each kind.
    last: [Option<RoundId>; 4],
}

impl Count {
    fn request(&mut self, r: &HoldRequest) {
        let k = match r {
            HoldRequest::PreVote { .. } => 0,
            HoldRequest::Grant { .. } => 1,
            HoldRequest::Confirm { .. } => 2,
            HoldRequest::Release { .. } => 3,
        };
        if self.last[k] != Some(r.round()) {
            self.last[k] = Some(r.round());
            self.rounds[k] = self.rounds[k].saturating_add(1);
        }
        self.requests[k] = self.requests[k].saturating_add(1);
    }
}

impl World {
    /// Who holds in its own eyes, with the epoch, and what each voter keeps
    /// and names, on one line.
    pub fn summary(&self) -> String {
        let holds: Vec<_> = (CANDIDATES.iter().zip(&self.candidates))
            .filter_map(|(&c, cand)| Some((c, cand.holding()?.epoch)))
            .collect();
        let voters: Vec<_> = (VOTERS.iter().zip(&self.voters))
            .map(|(&v, voter)| {
                let kept = voter.holding().map(|h| h.worker);
                (v, kept, voter.named())
            })
            .collect();
        format!(
            "holds {holds:?}; voters (keeps, names) {voters:?}; sent {}",
            self.sent
        )
    }

    /// What is in flight, one message a line.
    pub fn in_flight(&self) -> String {
        let mut out = String::new();
        for ((from, to), queue) in &self.links {
            for msg in queue {
                let what = match msg {
                    Msg::Request(r) => format!("{r:?}"),
                    Msg::Reply(r) => format!("{:?}", r.reply),
                    Msg::Withdraw(round) => format!("Withdraw({round:?})"),
                    Msg::Peer(m) => format!("{m:?}"),
                    Msg::Effect(_) => "effect".into(),
                };
                out += &format!("  {from}->{to} {what}\n");
            }
        }
        out
    }
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The next message from the first to the second arrives, or the
    /// links find no way for it.
    Deliver(WorkerId, WorkerId),
    /// A voter learns that the holder is dead.
    Dead(WorkerId),
    /// Membership's heartbeat comes to a candidate.
    Heartbeat(WorkerId),
    /// The ranks of 20 and 30 turn around.
    Rerank,
    /// The voter misses the release that the candidate sent it next, as
    /// one that is down then: its link says so.
    Miss(WorkerId, WorkerId),
    /// The candidate asks the voters whose keys it does not know for them.
    Probe(WorkerId),
    /// A copy of the candidate's older pre-vote, sent over a link that
    /// closed, comes to the voter after the newer one.
    Late(WorkerId, WorkerId),
    /// The link from the candidate to the voter, which the candidate's
    /// last request to it reached, closes and opens again: the voter is
    /// back, and then the links report that no way took that request.
    Reopen(WorkerId, WorkerId),
    /// The link from the candidate to the voter closes with the grant it
    /// carries next: the links report that no way took it, and it comes to
    /// the voter later, over the link that closed.
    Delay(WorkerId, WorkerId),
    /// The grant that the link from the candidate to the voter held back
    /// comes.
    Arrive(WorkerId, WorkerId),
    /// The candidate hears that the voter is back, over the link that
    /// opened again for a grant that came late or after a missed release.
    Reopened(WorkerId, WorkerId),
}

/// What a check saw over the states it explored: the states past the
/// bound, and the most of each count.
#[derive(Debug, Default)]
pub struct Seen {
    /// States in which the members had sent more than their allowance
    /// ([`WaitsModel::allowance`]):
    /// the search goes no further from them, so a check that has any is
    /// incomplete.
    pub over: AtomicUsize,
    /// The most messages a run sent.
    pub sent: AtomicU32,
    /// Per candidate, the most rounds of each kind: pre-vote, grant,
    /// confirm, release.
    pub rounds: [AtomicU8; 4],
    /// Per candidate, the most requests of each kind.
    pub requests: [AtomicU8; 4],
    /// Per candidate, the most withdrawals.
    pub withdraws: AtomicU8,
    /// Per candidate, the most messages to other members.
    pub peers: AtomicU8,
    /// Per candidate, the most second answers of voters.
    pub second: AtomicU8,
    /// What each candidate sent on a run that sent the most, and the
    /// rounds it was in at its end: which messages make a run long.
    pub longest: Mutex<Option<Longest>>,
}

/// A run that sent the most messages, as far as it went.
#[derive(Clone, Debug)]
pub struct Longest {
    /// Messages sent.
    pub sent: u32,
    /// What each candidate sent.
    pub by: [Count; 3],
    /// Answers of voters to a pre-vote that waited, to each candidate.
    pub second: [u8; 3],
    /// The messages in flight at its end.
    pub in_flight: String,
}

impl Seen {
    fn take(&self, w: &World, over: bool) {
        let max = |a: &AtomicU8, v: u8| a.fetch_max(v, Ordering::Relaxed);
        if self.sent.fetch_max(w.sent, Ordering::Relaxed) < w.sent {
            let mut longest = self.longest.lock().expect("not poisoned");
            if longest.as_ref().is_none_or(|l| l.sent < w.sent) {
                *longest = Some(Longest {
                    sent: w.sent,
                    by: w.by.clone(),
                    second: w.second,
                    in_flight: w.in_flight(),
                });
            }
        }
        if over {
            self.over.fetch_add(1, Ordering::Relaxed);
        }
        for (c, by) in w.by.iter().enumerate() {
            for k in 0..4 {
                max(&self.rounds[k], by.rounds[k]);
                max(&self.requests[k], by.requests[k]);
            }
            max(&self.withdraws, by.withdraws);
            max(&self.peers, by.peers);
            max(&self.second, w.second[c]);
        }
    }
}

/// The model: which links are up, and how many heartbeats come.
#[derive(Clone, Debug)]
pub struct WaitsModel {
    /// The links that are up, each as a pair of members, least first
    /// ([`links`]).
    pub links: BTreeSet<(WorkerId, WorkerId)>,
    /// Heartbeats per candidate.
    pub beats: u8,
    /// How often the ranks of 20 and 30 may turn around.
    pub reranks: u8,
    /// How many releases voters may miss.
    pub misses: u8,
    /// How often candidates may probe for keys, at any moment.
    pub probes: u8,
    /// How many older pre-votes may come late.
    pub lates: u8,
    /// How many links may close and open again.
    pub reopens: u8,
    /// How many grants may come late, after the links reported that no
    /// way took them.
    pub delays: u8,
    /// What the check saw, shared by every copy of the model.
    pub seen: Arc<Seen>,
    /// Voters forget a withdrawn round once no pre-vote that it concerns
    /// can still come. `false` keeps every one, to check that forgetting
    /// changes no answer.
    pub prune: bool,
    /// Each state keeps what each candidate sent, by kind ([`World::by`],
    /// [`World::second`]). `false` keeps none, so that runs that differ
    /// only in those counts end in the same state: the check then shows
    /// the most messages a run sent, and not their kinds.
    pub counts: bool,
    /// A run stops once the members sent more than their allowance
    /// ([`WaitsModel::allowance`]), or, if not 0, more than this many
    /// messages, to measure how far runs go.
    pub cut: u32,
}

impl WaitsModel {
    fn config() -> HoldConfig {
        HoldConfig::new(VOTERS)
            .expect("three voters")
            .with_scheme(MODEL)
    }

    /// The events of the run so far: holds taken, voters that learnt the
    /// holder dead, faults used of each budget, and heartbeats. Each is
    /// bounded per run: the budgets and heartbeats by the model, the
    /// deaths by the voters, and the holds as a holder hands over only to a
    /// better-ranked claim, of 3 ranks that turn at most
    /// [`WaitsModel::reranks`] times. A heartbeat counts only because the
    /// model gives a bounded number of them; unbounded, a run that sent at
    /// most [`PER_EVENT`] messages per heartbeat would pass for ever.
    pub fn events(&self, w: &World) -> u32 {
        let used = |budget: u8, left: u8| u32::from(budget - left);
        let beats: u32 = w.beats.iter().map(|&b| used(self.beats, b)).sum();
        u32::from(w.holds)
            + w.knows.len() as u32
            + used(self.reranks, w.reranks)
            + used(self.misses, w.misses)
            + used(self.probes, w.probes)
            + used(self.lates, w.lates)
            + used(self.reopens, w.reopens)
            + used(self.delays, w.delays)
            + beats
    }

    /// The messages that the members may have sent by `w`: [`PER_EVENT`]
    /// for the start and for each event ([`events`](Self::events)). A run
    /// that sends more without an event, as one that goes round for ever,
    /// fails.
    pub fn allowance(&self, w: &World) -> u32 {
        PER_EVENT * (1 + self.events(w))
    }

    /// The candidates that hold the hold in their own eyes.
    pub fn holders(w: &World) -> Vec<WorkerId> {
        (CANDIDATES.iter().zip(&w.candidates))
            .filter(|(_, c)| c.holding().is_some())
            .map(|(&id, _)| id)
            .collect()
    }

    fn index(candidate: WorkerId) -> Option<usize> {
        CANDIDATES.iter().position(|&c| c == candidate)
    }

    /// Sends what candidate `c` asked for.
    fn outputs(w: &mut World, c: usize, out: Vec<Output>) {
        let from = CANDIDATES[c];
        for o in out {
            let by = &mut w.by[c];
            let (to, msg) = match o {
                Output::Request(to, r) => {
                    by.request(&r);
                    if let HoldRequest::PreVote {
                        round, probe: true, ..
                    } = r
                    {
                        w.probed.insert((from, round));
                    }
                    if let HoldRequest::PreVote { round, .. } = r
                        && let Some(v) = VOTERS.iter().position(|&v| v == to)
                        && w.voters[v]
                            .withdrawn(from)
                            .is_some_and(|gone| gone >= round)
                    {
                        w.late_pre_vote = true;
                    }
                    (to, Msg::Request(r))
                }
                Output::Peer(to, m) => {
                    by.peers = by.peers.saturating_add(1);
                    (to, Msg::Peer(m))
                }
                Output::Withdraw(to, round) => {
                    by.withdraws = by.withdraws.saturating_add(1);
                    (to, Msg::Withdraw(round))
                }
                Output::Event(_) => continue,
            };
            send(w, from, to, msg);
        }
    }

    /// Sends what voter `v` answers waiting pre-votes now.
    fn due(&self, w: &mut World, v: usize) {
        let id = VOTERS[v];
        while let Some((to, reply)) = w.voters[v].due() {
            if let Some(c) = Self::index(to) {
                w.second[c] = w.second[c].saturating_add(1);
            }
            let signed = SignedReply::sign(reply, to, &Instance::default(), 0, &ModelKey(id));
            send(w, id, to, Msg::Reply(signed));
        }
    }

    fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(request) => {
                let (Some(c), Some(v)) = (Self::index(from), VOTERS.iter().position(|&v| v == to))
                else {
                    return;
                };
                if !self.reaches(from, to) {
                    let out = w.candidates[c].unreachable(to, request.round());
                    Self::outputs(w, c, out);
                    return;
                }
                // Kept only when older pre-votes may come late, as each
                // record makes states apart that are alike otherwise.
                if self.lates > 0
                    && let HoldRequest::PreVote {
                        round,
                        probe: false,
                        ..
                    } = request
                {
                    let newest = w.newest.get(&(from, to)).map(HoldRequest::round);
                    if newest.is_none_or(|n| n < round) {
                        let before = w.newest.insert((from, to), request.clone());
                        if let Some(before) = before {
                            w.older.insert((from, to), before);
                        }
                    }
                }
                if self.reopens > 0 {
                    w.reached.insert((from, to), request.round());
                }
                let voter = &mut w.voters[v];
                voter.lifetime(from, 1);
                let reply = voter.handle(from, &request);
                let signed = SignedReply::sign(reply, from, &Instance::default(), 0, &ModelKey(to));
                send(w, to, from, Msg::Reply(signed));
                self.due(w, v);
            }
            Msg::Withdraw(round) => {
                let Some(v) = VOTERS.iter().position(|&v| v == to) else {
                    return;
                };
                if self.reaches(from, to) {
                    w.voters[v].withdraw(from, round);
                    self.due(w, v);
                }
            }
            Msg::Reply(reply) => {
                let Some(c) = Self::index(to) else { return };
                if let Some(heard) = w.heard.get_mut(&(to, from)) {
                    *heard = Some(match reply.reply {
                        HoldReply::PreVote {
                            refusal: Some(Refusal::Held { holder }),
                            ..
                        }
                        | HoldReply::Refused {
                            refusal: Refusal::Held { holder },
                            ..
                        } => Some(holder),
                        _ => None,
                    });
                }
                let out = w.candidates[c].handle(from, reply);
                Self::outputs(w, c, out);
            }
            Msg::Peer(m) => {
                // The dead holder takes nothing, and a member that no way
                // reaches hears nothing; the sender of a claim hears that
                // no way took it.
                let reached = Self::index(to).filter(|_| self.reaches(from, to));
                let Some(c) = reached else {
                    if let (PeerMessage::Back { claims: true, .. }, Some(s)) =
                        (&m, Self::index(from))
                    {
                        let out = w.candidates[s].back_lost(to);
                        // The voters it counts out for that member count
                        // as reported now.
                        let marked = (w.candidates[s].unreleased().iter())
                            .filter(|&(_, &h)| h == to)
                            .map(|(&v, _)| (from, v))
                            .collect::<Vec<_>>();
                        for key in marked {
                            w.heard.insert(key, None);
                        }
                        Self::outputs(w, s, out);
                    }
                    return;
                };
                if let PeerMessage::Unreleased { voter, .. } = &m {
                    w.heard.insert((to, *voter), None);
                }
                let waited = w.candidates[c].is_attempting();
                let out = w.candidates[c].handle_peer(from, m);
                let releases = (out.iter())
                    .any(|o| matches!(o, Output::Request(_, HoldRequest::Release { .. })));
                if waited && releases {
                    let claimer = Self::index(from).expect("a candidate");
                    w.made_way |= 1 << (3 * c + claimer);
                }
                Self::outputs(w, c, out);
            }
            Msg::Effect(_) => {}
        }
    }
}

/// Sends `msg` from `from` to `to`, after what that link carries already.
fn send(w: &mut World, from: WorkerId, to: WorkerId, msg: Msg) {
    w.sent += 1;
    w.links.entry((from, to)).or_default().push_back(msg);
}

/// Grants the hold to the dead holder at every voter, as it once was.
fn granted() -> Vec<HoldVoter> {
    let mut voters: Vec<HoldVoter> = VOTERS.iter().map(|_| HoldVoter::new()).collect();
    let mut holder = HoldCandidate::new(DEAD, 1, WaitsModel::config(), 0);
    let mut queue: VecDeque<Output> = holder.resume().into();
    while let Some(o) = queue.pop_front() {
        let v = |to| VOTERS.iter().position(|&v| v == to).expect("a voter");
        match o {
            Output::Request(to, request) => {
                let voter = &mut voters[v(to)];
                voter.lifetime(DEAD, 1);
                let reply = voter.handle(DEAD, &request);
                let signed = SignedReply::sign(reply, DEAD, &Instance::default(), 0, &ModelKey(to));
                queue.extend(holder.handle(to, signed));
            }
            Output::Withdraw(to, round) => voters[v(to)].withdraw(DEAD, round),
            Output::Peer(..) | Output::Event(_) => {}
        }
    }
    assert!(holder.holding().is_some(), "the first holder holds");
    voters
}

impl WaitsModel {
    /// Whether nothing can happen in `w` any more.
    fn is_end(&self, w: &World) -> bool {
        let mut actions = Vec::new();
        self.enabled(w, &mut actions);
        (actions.into_iter()).all(|a| self.step(w, a).is_none())
    }
}

impl World {
    /// What is left to use up without sending: the messages in flight
    /// and held back, the older pre-votes that may still come, the voters
    /// that may still learn the holder dead, and every budget. Each step
    /// sends a message or makes this smaller, and the messages sent are
    /// bounded by their allowance ([`WaitsModel::allowance`]): no run goes
    /// on for ever.
    fn left(&self) -> usize {
        let queued: usize = self.links.values().map(VecDeque::len).sum();
        let beats: usize = self.beats.iter().map(|&b| usize::from(b)).sum();
        let budgets = [
            self.reranks,
            self.misses,
            self.probes,
            self.lates,
            self.reopens,
        ];
        queued
            // A grant that may still be held back, and one held back,
            // count twice: once for itself, once for the news of the link
            // that opens for it.
            + 2 * usize::from(self.delays)
            + 2 * self.delayed.len()
            + self.opened.len()
            + self.older.len()
            + (VOTERS.len() - self.knows.len())
            + beats
            + budgets.iter().map(|&b| usize::from(b)).sum::<usize>()
    }
}

impl Model for WaitsModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut w = World {
            voters: granted(),
            candidates: (CANDIDATES.iter().enumerate())
                .map(|(i, &c)| HoldCandidate::new(c, 1, Self::config(), i as u32 + 1))
                .collect(),
            knows: BTreeSet::new(),
            beats: vec![self.beats; CANDIDATES.len()],
            links: BTreeMap::new(),
            sent: 0,
            made_way: 0,
            reranks: self.reranks,
            misses: self.misses,
            by: Default::default(),
            second: [0; 3],
            probes: self.probes,
            lates: self.lates,
            probed: BTreeSet::new(),
            newest: BTreeMap::new(),
            older: BTreeMap::new(),
            came_late: false,
            reached: BTreeMap::new(),
            reopens: self.reopens,
            reopened: false,
            delayed: BTreeMap::new(),
            opened: BTreeSet::new(),
            holds: 0,
            heard: BTreeMap::new(),
            delays: self.delays,
            came_delayed: false,
            late_pre_vote: false,
        };
        for (c, &id) in CANDIDATES.iter().enumerate() {
            let mut out = w.candidates[c].voters_out_of_reach(self.gone(id));
            out.extend(w.candidates[c].resume());
            Self::outputs(&mut w, c, out);
        }
        self.forget_counts(&mut w);
        vec![w]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        self.seen.take(w, w.sent > self.allowance(w));
        self.enabled(w, actions);
    }

    fn next_state(&self, before: &World, action: Action) -> Option<World> {
        self.step(before, action)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        self.checked()
    }
}

impl WaitsModel {
    /// The actions that may come next in `w`. A run that passed the bound
    /// goes no further: the property says so, and the check counts it as
    /// incomplete.
    fn enabled(&self, w: &World, actions: &mut Vec<Action>) {
        let cut = match self.cut {
            0 => self.allowance(w),
            cut => cut,
        };
        if w.sent > cut {
            return;
        }
        actions.extend(w.links.keys().map(|&(from, to)| Action::Deliver(from, to)));
        for v in VOTERS {
            if !w.knows.contains(&v) {
                actions.push(Action::Dead(v));
            }
        }
        for (i, &c) in CANDIDATES.iter().enumerate() {
            if w.beats[i] > 0 {
                actions.push(Action::Heartbeat(c));
            }
        }
        if w.reranks > 0 {
            actions.push(Action::Rerank);
        }
        if w.misses > 0 {
            let releases = (w.links.iter()).filter(|(_, queue)| {
                matches!(
                    queue.front(),
                    Some(Msg::Request(HoldRequest::Release { .. }))
                )
            });
            actions.extend(releases.map(|(&(from, to), _)| Action::Miss(from, to)));
        }
        if w.probes > 0 {
            actions.extend(CANDIDATES.map(Action::Probe));
        }
        if w.lates > 0 {
            actions.extend(w.older.keys().map(|&(c, v)| Action::Late(c, v)));
        }
        if w.reopens > 0 {
            actions.extend(w.reached.keys().map(|&(c, v)| Action::Reopen(c, v)));
        }
        if w.delays > 0 {
            let grants = (w.links.iter()).filter(|(_, queue)| {
                matches!(queue.front(), Some(Msg::Request(HoldRequest::Grant { .. })))
            });
            actions.extend(grants.map(|(&(from, to), _)| Action::Delay(from, to)));
        }
        actions.extend(w.delayed.keys().map(|&(c, v)| Action::Arrive(c, v)));
        actions.extend(w.opened.iter().map(|&(c, v)| Action::Reopened(c, v)));
    }

    fn step(&self, before: &World, action: Action) -> Option<World> {
        let mut w = before.clone();
        match action {
            Action::Deliver(from, to) => {
                let queue = w.links.get_mut(&(from, to))?;
                let msg = queue.pop_front()?;
                if queue.is_empty() {
                    w.links.remove(&(from, to));
                }
                self.deliver(&mut w, Envelope { from, to, msg });
            }
            Action::Dead(id) => {
                w.knows.insert(id);
                let v = VOTERS.iter().position(|&v| v == id)?;
                w.voters[v].verdict(DEAD, Verdict::Dead);
                self.due(&mut w, v);
            }
            Action::Miss(from, to) => {
                let queue = w.links.get_mut(&(from, to))?;
                let Some(Msg::Request(request)) = queue.pop_front() else {
                    return None;
                };
                if queue.is_empty() {
                    w.links.remove(&(from, to));
                }
                w.misses -= 1;
                // The voter is back later: the candidate hears so.
                w.opened.insert((from, to));
                let c = Self::index(from)?;
                let out = w.candidates[c].unreachable(to, request.round());
                Self::outputs(&mut w, c, out);
            }
            Action::Rerank => {
                w.reranks -= 1;
                let (a, b) = (w.candidates[1].rank(), w.candidates[2].rank());
                let out = w.candidates[1].set_rank(b);
                Self::outputs(&mut w, 1, out);
                let out = w.candidates[2].set_rank(a);
                Self::outputs(&mut w, 2, out);
            }
            Action::Probe(id) => {
                let c = Self::index(id)?;
                let out = w.candidates[c].probe();
                if out.is_empty() {
                    return None;
                }
                w.probes -= 1;
                Self::outputs(&mut w, c, out);
            }
            Action::Late(from, to) => {
                let request = w.older.remove(&(from, to))?;
                w.lates -= 1;
                w.came_late = true;
                self.deliver(
                    &mut w,
                    Envelope {
                        from,
                        to,
                        msg: Msg::Request(request),
                    },
                );
            }
            Action::Reopen(from, to) => {
                let round = *w.reached.get(&(from, to))?;
                w.reopens -= 1;
                w.reopened = true;
                let c = Self::index(from)?;
                let mut out = w.candidates[c].voter_back(to);
                out.extend(w.candidates[c].unreachable(to, round));
                Self::outputs(&mut w, c, out);
            }
            Action::Delay(from, to) => {
                let queue = w.links.get_mut(&(from, to))?;
                let Some(Msg::Request(request)) = queue.pop_front() else {
                    return None;
                };
                if queue.is_empty() {
                    w.links.remove(&(from, to));
                }
                w.delays -= 1;
                let round = request.round();
                w.delayed.insert((from, to), request);
                let c = Self::index(from)?;
                let out = w.candidates[c].unreachable(to, round);
                Self::outputs(&mut w, c, out);
            }
            Action::Arrive(from, to) => {
                let request = w.delayed.remove(&(from, to))?;
                w.came_delayed = true;
                self.deliver(
                    &mut w,
                    Envelope {
                        from,
                        to,
                        msg: Msg::Request(request),
                    },
                );
                w.opened.insert((from, to));
            }
            Action::Reopened(from, to) => {
                w.opened.remove(&(from, to));
                let c = Self::index(from)?;
                let out = w.candidates[c].voter_back(to);
                Self::outputs(&mut w, c, out);
            }
            Action::Heartbeat(id) => {
                let c = Self::index(id)?;
                w.beats[c] -= 1;
                let mut out = w.candidates[c].heartbeat();
                out.extend(w.candidates[c].resume());
                Self::outputs(&mut w, c, out);
            }
        }
        let held = Self::holders(before);
        if Self::holders(&w).iter().any(|h| !held.contains(h)) {
            w.holds = w.holds.saturating_add(1);
        }
        assert!(
            w.sent > before.sent || (w.sent == before.sent && w.left() < before.left()),
            "{action:?} neither sent a message nor used one up"
        );
        if self.prune {
            Self::forget_withdrawn(&mut w);
        }
        self.forget_counts(&mut w);
        Some(w)
    }

    /// Forgets what each candidate sent, by kind, unless the check keeps
    /// it ([`WaitsModel::counts`]).
    fn forget_counts(&self, w: &mut World) {
        if !self.counts {
            w.by = Default::default();
            w.second = [0; 3];
        }
    }

    /// A voter's withdrawn round matters only to a pre-vote of it or an
    /// older one that may still come: one on its link, or, while pre-votes
    /// may still come late, the newest or the older one kept for that. Once
    /// none may, it is forgotten, which changes no answer and merges states
    /// that differ only in it.
    fn forget_withdrawn(w: &mut World) {
        let World {
            voters,
            links,
            newest,
            older,
            lates,
            ..
        } = w;
        for (&id, voter) in VOTERS.iter().zip(voters.iter_mut()) {
            voter.forget_withdrawn_unless(|from, withdrawn| {
                let early = |r: &HoldRequest| {
                    matches!(r, HoldRequest::PreVote { round, .. } if *round <= withdrawn)
                };
                let on_link = links.get(&(from, id)).is_some_and(|queue| {
                    queue
                        .iter()
                        .any(|m| matches!(m, Msg::Request(r) if early(r)))
                });
                let late = *lates > 0
                    && (newest.get(&(from, id)).is_some_and(early)
                        || older.get(&(from, id)).is_some_and(early));
                on_link || late
            });
        }
    }

    fn checked(&self) -> Vec<Property<Self>> {
        vec![
            // Every step sends a message, or uses up one in flight or a
            // budget ([`World::left`]): the states form no cycle, and
            // every run ends where nothing can happen any more. So a
            // holder comes on every run exactly when every such end has
            // one, a property of states alone, checked without a search
            // for cycles. By then every voter knows the holder dead, as a
            // voter that does not can still learn it.
            Property::always(
                "once the holder is dead, a candidate that reaches a quorum leads to a holder",
                |m: &Self, w: &World| {
                    w.sent > m.allowance(w)
                        || !m.some_reaches()
                        || !Self::holders(w).is_empty()
                        || !m.is_end(w)
                },
            ),
            Property::always(
                "the messages stay within the bound",
                |m: &Self, w: &World| w.sent <= m.allowance(w),
            ),
            Property::always(
                "no pre-vote goes out of a round withdrawn at its voter",
                |_, w: &World| !w.late_pre_vote,
            ),
            Property::always(
                "a voter counts out of reach on a report only until the candidate hears from it otherwise",
                |_, w: &World| {
                    (CANDIDATES.iter().zip(&w.candidates)).all(|(&c, cand)| {
                        (cand.unreleased().iter()).all(|(&v, &m)| match w.heard.get(&(c, v)) {
                            Some(None) => true,
                            Some(Some(named)) => *named == Some(m),
                            None => false,
                        })
                    })
                },
            ),
            Property::always("no two candidates hold at once", |_, w: &World| {
                Self::holders(w).len() <= 1
            }),
            Property::always(
                "a voter names nobody while another member holds there",
                |_, w: &World| {
                    w.voters.iter().all(|v| match (v.named(), v.holding()) {
                        (Some(n), Some(h)) => h.worker == n,
                        _ => true,
                    })
                },
            ),
            Property::always(
                "a voter names only a candidate that asked to wait",
                |_, w: &World| {
                    (VOTERS.iter().zip(&w.voters)).all(|(_, v)| {
                        v.named().is_none_or(|n| {
                            v.kept_round(n).is_none_or(|r| !w.probed.contains(&(n, r)))
                        })
                    })
                },
            ),
            Property::always(
                "a voter keeps the newest pre-vote of each candidate",
                |_, w: &World| {
                    w.newest.iter().all(|(&(c, v), newest)| {
                        let v = VOTERS.iter().position(|&x| x == v).expect("a voter");
                        let kept = w.voters[v].kept_round(c);
                        kept.is_none_or(|r| r >= newest.round())
                    })
                },
            ),
            Property::sometimes("an older pre-vote comes late", |_, w: &World| w.came_late),
            Property::sometimes("a link opens again", |_, w: &World| w.reopened),
            Property::sometimes("a grant comes late", |_, w: &World| w.came_delayed),
            Property::sometimes("a candidate holds", |_, w: &World| {
                !Self::holders(w).is_empty()
            }),
            Property::sometimes(
                "a waiting candidate makes way for a better-ranked claim",
                |_, w: &World| w.made_way != 0,
            ),
            Property::sometimes("20 and 30 make way for each other", |_, w: &World| {
                // 20 for 30, and 30 for 20.
                w.made_way & (1 << 5) != 0 && w.made_way & (1 << 7) != 0
            }),
        ]
    }
}
