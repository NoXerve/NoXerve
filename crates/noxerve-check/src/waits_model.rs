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
//!   through one or two relays along links that `via` records list, the
//!   paths that the runtime's relay order is sure to try
//!   ([`WaitsModel::reaches`], [`links`]). A request that no way takes
//!   arrives nowhere, and the candidate's links say so
//!   ([`HoldCandidate::unreachable`]); a `back` that no way takes is
//!   lost, and its sender hears so ([`HoldCandidate::back_lost`]).
//!   Membership has told each candidate which voters are out of its
//!   reach ([`HoldCandidate::voters_out_of_reach`]).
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
//!   [`WaitsModel::reopens`] times: the candidate hears that the link
//!   closed ([`HoldCandidate::link_closed`]), then that the voter is back
//!   ([`HoldCandidate::voter_back`]), and only then that no way took that
//!   request ([`HoldCandidate::unreachable`]), a report that comes late.
//!   The voter takes in the close of that link, by its id, at any moment
//!   after, also after what the next link carried
//!   ([`HoldVoter::link_closed`]).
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
//! - always: a candidate believes its pre-vote waits at a voter only while
//!   the voter keeps it, waiting or named, or what the voter said of it
//!   last made it wait no more ([`World::waits_kept`]);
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
use std::sync::Arc;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{
    HoldCandidate, HoldConfig, HoldReply, HoldRequest, HoldVoter, Instance, Output, PeerMessage,
    Refusal, RoundId, SignedReply, Verdict,
};
use stateright::{Model, Property};

mod laws;
pub mod links;
mod seen;

pub use seen::{Count, Longest, Seen};

use crate::hold_model::{Envelope, Msg};
use crate::{MODEL, ModelKey};

/// The holder at first, dead.
const DEAD: WorkerId = 9;

/// The candidates, best rank first.
pub const CANDIDATES: [WorkerId; 3] = [10, 20, 30];

/// The voters that live.
pub const VOTERS: [WorkerId; 3] = [1, 2, 3];

/// Voters dead from the start, with [`WaitsModel::dead_voters`]: then the
/// quorum, 3 of 5, is every voter that lives.
pub const DEAD_VOTERS: [WorkerId; 2] = [4, 5];

/// The messages that one attempt of a candidate may send, with `voters`
/// voters, `live` of which answer, among `candidates` candidates: a
/// pre-vote round of a request to each voter, an answer and a second answer
/// of each live one, and a withdrawal to each voter; a grant round and a
/// release round, each of a request to each voter and an answer of each
/// live one; a `back` to each other candidate; and one take-over. With 3
/// voters, all live, and 3 candidates: 12 + 6 + 6 + 2 + 1 = 27. With 5
/// voters, 3 of them live: 16 + 8 + 8 + 2 + 1 = 35.
pub const fn per_attempt(voters: u32, live: u32, candidates: u32) -> u32 {
    let pre_vote = 2 * voters + 2 * live;
    let grant = voters + live;
    let release = voters + live;
    pre_vote + grant + release + (candidates - 1) + 1
}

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
    /// A voter's naming moved from one member, whose pre-vote still waits
    /// there, straight to another that does not rank before it, while its
    /// newest epoch stayed the same. A member that withdrew, holds or whose
    /// link closed gives the naming up, to any waiter.
    pub named_worse: bool,
    /// The id of the link from each candidate to each voter, by candidate
    /// and voter, once it opened again: 0 at first. Kept only when links
    /// may open again.
    link: BTreeMap<(WorkerId, WorkerId), u8>,
    /// Links that closed, by candidate, voter and id, whose close the voter
    /// has not taken in yet: it may come after what the next link carried.
    closes: BTreeSet<(WorkerId, WorkerId, u8)>,
    /// What each voter said last of a pre-vote to each candidate, by voter
    /// and candidate: its round and its refusal.
    said: BTreeMap<(WorkerId, WorkerId), (RoundId, Option<Refusal>)>,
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
    /// The voter takes in that the link from the candidate with this id
    /// closed, at any moment after it did, also after what the next link
    /// carried.
    Closed(WorkerId, WorkerId, u8),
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
    /// The group has two voters more, dead from the start and known so
    /// ([`DEAD_VOTERS`]): no member links to them.
    pub dead_voters: bool,
}

impl WaitsModel {
    fn config(&self) -> HoldConfig {
        let dead = DEAD_VOTERS.iter().filter(|_| self.dead_voters);
        HoldConfig::new(VOTERS.iter().chain(dead).copied())
            .expect("voters")
            .with_scheme(MODEL)
    }

    /// The events of the run so far: holds taken, voters that learnt the
    /// holder dead, faults used of each budget, and heartbeats. Each is
    /// bounded per run: the budgets and heartbeats by the model, the
    /// deaths by the voters, and the holds as a holder hands over only to a
    /// better-ranked claim, of 3 ranks that turn at most
    /// [`WaitsModel::reranks`] times. A heartbeat counts only because the
    /// model gives a bounded number of them; unbounded, a run that sent at
    /// most [`per_event`](Self::per_event) messages per heartbeat would
    /// pass for ever.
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

    /// The messages that the members may send for each event: after an
    /// event, each candidate may make one attempt more
    /// ([`per_attempt`]). 3 × 27 = 81 with 3 voters, all live; 3 × 35 = 105
    /// with 2 more, dead.
    pub fn per_event(&self) -> u32 {
        let n = self.config().voters().len() as u32;
        let dead = DEAD_VOTERS.iter().filter(|_| self.dead_voters).count() as u32;
        let live = n - dead;
        let candidates = CANDIDATES.len() as u32;
        candidates * per_attempt(n, live, candidates)
    }

    /// The messages that the members may have sent by `w`:
    /// [`per_event`](Self::per_event) for the start and for each event
    /// ([`events`](Self::events)). A run that sends more without an event,
    /// as one that goes round for ever, fails.
    pub fn allowance(&self, w: &World) -> u32 {
        self.per_event() * (1 + self.events(w))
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
            say(w, id, to, &reply);
            let signed = SignedReply::sign(reply, to, &Instance::default(), 0, &ModelKey(id));
            send(w, id, to, Msg::Reply(signed));
        }
    }

    fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(request) => {
                let Some(c) = Self::index(from) else { return };
                let v = VOTERS.iter().position(|&v| v == to);
                let Some(v) = v.filter(|_| self.reaches(from, to)) else {
                    let out = w.candidates[c].unreachable(to, request.round());
                    Self::outputs(w, c, out);
                    return;
                };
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
                let link = u64::from(w.link.get(&(from, to)).copied().unwrap_or_default());
                let voter = &mut w.voters[v];
                voter.lifetime(from, 1);
                // The voter sees a path from a member exactly where one
                // reaches it: the model's links never change.
                let reply = voter.handle_on(from, link, &request, |m| self.reaches(m, to));
                say(w, to, from, &reply);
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

/// Takes in what voter `voter` says to `candidate`: of a pre-vote, its
/// round and its refusal.
/// Records `reply` as the last word of `voter` to `candidate`, unless it
/// answers a pre-vote other than the one the voter keeps for it: a probe,
/// or a late or a refused pre-vote, says nothing of the one that waits
/// there.
fn say(w: &mut World, voter: WorkerId, candidate: WorkerId, reply: &HoldReply) {
    if let &HoldReply::PreVote { round, refusal, .. } = reply {
        let kept = (VOTERS.iter().position(|&v| v == voter))
            .and_then(|i| w.voters[i].kept_round(candidate));
        if kept.is_some_and(|k| k != round) {
            return;
        }
        w.said.insert((voter, candidate), (round, refusal));
    }
}

/// Whether `refusal`, of a pre-vote of `candidate`, makes it wait: `held`
/// naming another member, or `named`.
pub fn makes_wait(candidate: WorkerId, refusal: Option<Refusal>) -> bool {
    matches!(refusal, Some(Refusal::Held { holder }) if holder != candidate)
        || matches!(refusal, Some(Refusal::Named { .. }))
}

/// Sends `msg` from `from` to `to`, after what that link carries already.
fn send(w: &mut World, from: WorkerId, to: WorkerId, msg: Msg) {
    w.sent += 1;
    w.links.entry((from, to)).or_default().push_back(msg);
}

/// Grants the hold to the dead holder at every voter, as it once was.
fn granted(config: HoldConfig) -> Vec<HoldVoter> {
    let mut voters: Vec<HoldVoter> = VOTERS.iter().map(|_| HoldVoter::new()).collect();
    let mut holder = HoldCandidate::new(DEAD, 1, config, 0);
    let mut queue: VecDeque<Output> = holder.resume().into();
    while let Some(o) = queue.pop_front() {
        let v = |to| VOTERS.iter().position(|&v| v == to).expect("a voter");
        match o {
            // A dead voter answers nothing.
            Output::Request(to, _) if DEAD_VOTERS.contains(&to) => {}
            Output::Request(to, request) => {
                let voter = &mut voters[v(to)];
                voter.lifetime(DEAD, 1);
                let reply = voter.handle(DEAD, &request);
                let signed = SignedReply::sign(reply, DEAD, &Instance::default(), 0, &ModelKey(to));
                queue.extend(holder.handle(to, signed));
            }
            Output::Withdraw(to, _) if DEAD_VOTERS.contains(&to) => {}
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
        let budgets = [self.reranks, self.misses, self.probes, self.lates];
        queued
            // A grant that may still be held back, and one held back,
            // count twice: once for itself, once for the news of the link
            // that opens for it.
            + 2 * usize::from(self.delays)
            // A link that may still close and open again counts twice too:
            // once for itself, once for the voter's news of the close.
            + 2 * usize::from(self.reopens)
            + 2 * self.delayed.len()
            + self.opened.len()
            + self.closes.len()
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
            voters: granted(self.config()),
            candidates: (CANDIDATES.iter().enumerate())
                .map(|(i, &c)| HoldCandidate::new(c, 1, self.config(), i as u32 + 1))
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
            named_worse: false,
            link: BTreeMap::new(),
            closes: BTreeSet::new(),
            said: BTreeMap::new(),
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
        self.seen
            .take(w, self.events(w), w.sent > self.allowance(w));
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
        actions.extend(w.closes.iter().map(|&(c, v, id)| Action::Closed(c, v, id)));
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
                for (c, rank) in [(1, b), (2, a)] {
                    let mut out = w.candidates[c].set_rank(rank);
                    // It tells each member named in its attempt that now
                    // ranks after it, as the runtime does.
                    let after = |h: WorkerId| {
                        (Self::index(h)).is_some_and(|i| w.candidates[i].rank() > rank)
                    };
                    for holder in w.candidates[c].named_holders() {
                        if after(holder) {
                            out.extend(w.candidates[c].tell_rank(holder));
                        }
                    }
                    Self::outputs(&mut w, c, out);
                }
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
                // The voter takes in the close later, at any moment.
                let id = w.link.entry((from, to)).or_default();
                w.closes.insert((from, to, *id));
                *id += 1;
                let c = Self::index(from)?;
                let mut out = w.candidates[c].link_closed(to);
                out.extend(w.candidates[c].voter_back(to));
                out.extend(w.candidates[c].unreachable(to, round));
                Self::outputs(&mut w, c, out);
            }
            Action::Closed(from, to, id) => {
                w.closes.remove(&(from, to, id)).then_some(())?;
                let v = VOTERS.iter().position(|&v| v == to)?;
                w.voters[v].link_closed(from, u64::from(id));
                self.due(&mut w, v);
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
        for (old, new) in before.voters.iter().zip(&w.voters) {
            if let (Some(a), Some(b)) = (old.named(), new.named())
                && a != b
                && old.durable().highest == new.durable().highest
                && new.kept_round(a).is_some()
                && !new.ranks_before(b, a)
            {
                w.named_worse = true;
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
}
