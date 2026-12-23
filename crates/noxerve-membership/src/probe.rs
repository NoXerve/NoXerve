//! Probes: whom a member pings each round, the helpers it asks when no
//! ack comes, and how many rounds it waits per cluster.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;
use noxerve_placement::draw::Purpose;

use super::record::{Record, cluster};
use super::{Membership, mix, sample};
use crate::wire::{CLUSTER_KEY, Message, Status, Update};

/// How many running suspicions a probe puts to its target.
pub(super) const QUESTIONS: usize = 2;

/// How many of its own probes in a row an unconfirmed suspect must miss
/// before a member declares it dead. One lost-message streak is not enough.
pub(super) const CHECKS: u32 = 2;

/// A helper nacks once this many of its own ticks have passed since the
/// `PingReq` arrived: one full round, at least.
pub(super) const NACK_ROUNDS: u64 = 2;

/// A helper relays a late ack for this many rounds after its nack.
pub(super) const RELAY_ROUNDS: u64 = 2;

#[derive(Clone, Debug)]
pub(super) struct Probe {
    pub(super) target: WorkerId,
    /// The round the ping went out.
    pub(super) sent: u64,
    /// The round at which the direct phase ends.
    due: u64,
    /// The round at which it ends for a member whose local health score is
    /// 0. Once nobody was heard since the ping, the probe asks its helpers
    /// then, whatever the score: a member cut off finds it out as soon as a
    /// healthy one, since the others' verdict on it does not wait for its
    /// score either.
    base_due: u64,
    /// This member waits for an answer of the target.
    waited: bool,
    pub(super) indirect: Option<Indirect>,
}

/// The indirect part of a probe: the helpers asked, and their nacks.
#[derive(Clone, Debug)]
pub(super) struct Indirect {
    pub(super) helpers: BTreeSet<WorkerId>,
    pub(super) nacks: BTreeSet<WorkerId>,
    /// Nacks that make the target miss the probe.
    pub(super) need: usize,
    /// It asked the helpers that a check before a verdict asks.
    pub(super) check: bool,
    /// Helpers whose missing nack counts against this member's health.
    vouching: BTreeSet<WorkerId>,
    /// The round after which the probe ends inconclusive.
    give_up: u64,
    /// The round after which a member whose local health score is 0 would
    /// end it inconclusive. If nobody was heard since the ping by then, the
    /// probe counts as unanswered already: the evidence of being cut off
    /// does not wait for the score.
    base_give_up: u64,
    /// It counted as unanswered.
    counted: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Forward {
    pub(super) requester: WorkerId,
    pub(super) seq: u64,
    pub(super) target: WorkerId,
    /// The round the `PingReq` arrived.
    pub(super) received: u64,
    pub(super) nacked: bool,
    /// The members that the requester holds suspected or dead, with their
    /// incarnations.
    pub(super) doubts: Vec<(WorkerId, u64)>,
}

/// A shuffled round-robin list of probe targets: each member in it is
/// probed once per pass.
#[derive(Clone, Default)]
pub(super) struct Ring {
    order: Vec<WorkerId>,
    pos: usize,
}

/// A smoothed count of rounds an ack takes, and its mean deviation (RFC
/// 6298 over round counts).
#[derive(Clone, Copy, Debug)]
pub(super) struct Rtt {
    srtt: f64,
    rttvar: f64,
}

impl Rtt {
    fn new(sample: f64) -> Self {
        Self {
            srtt: sample,
            rttvar: sample / 2.0,
        }
    }

    fn add(&mut self, sample: f64) {
        self.rttvar += ((self.srtt - sample).abs() - self.rttvar) / 4.0;
        self.srtt += (sample - self.srtt) / 8.0;
    }

    fn rounds(&self) -> u32 {
        (self.srtt + 4.0 * self.rttvar).ceil() as u32
    }
}

impl Membership {
    /// With nobody left to hear but suspects, this member's own rounds are
    /// the progress of a suspicion that needs no witness: one put to this
    /// member and the suspect only.
    pub(super) fn own_progress(&mut self) {
        if self.others_to_hear() {
            return;
        }
        let n = self.len();
        for s in self.suspects.values_mut() {
            let first = s.first.map_or(n, |f| f.members);
            if !s.counted && self.config.witnesses_in(first) == 0 {
                s.progress += 1;
                s.counted = true;
            }
        }
    }

    /// Moves running probes on: an unanswered direct probe asks helpers,
    /// and a probe whose helpers did not answer in time ends inconclusive.
    pub(super) fn run_probes(&mut self) {
        let round = self.round;
        let mut escalate = Vec::new();
        let mut inconclusive = Vec::new();
        let quiet = |p: &Probe| self.last_fresh < p.sent;
        let mut unanswered = Vec::new();
        for (&seq, p) in &self.probes {
            match &p.indirect {
                None if round >= p.due || (round >= p.base_due && quiet(p)) => escalate.push(seq),
                Some(ind) if round >= ind.give_up => inconclusive.push(seq),
                Some(ind) if round >= ind.base_give_up && !ind.counted => unanswered.push(seq),
                _ => {}
            }
        }
        for seq in unanswered {
            self.count_once(seq);
        }
        for seq in escalate {
            self.escalate(seq);
        }
        for seq in inconclusive {
            self.inconclusive(seq);
        }
    }

    /// The direct phase of probe `seq` ended without an ack: asks helpers
    /// to probe the target, or, with nobody to ask, counts a direct miss.
    fn escalate(&mut self, seq: u64) {
        let Some(p) = self.probes.get(&seq) else {
            return;
        };
        let (target, sent, waited) = (p.target, p.sent, p.waited);
        self.hears_nobody |= self.last_fresh < sent;
        let addr = self.members.get(&target).map(|r| r.addr.clone());
        let Some(target_addr) = addr else {
            self.probes.remove(&seq);
            return;
        };
        let check = self.check(target);
        // For a check, one helper more than have to answer.
        let k = check.map_or(0, |(need, _)| need + 1);
        let k = k.max(self.config.indirect_checks);
        // Many may be gone with the target, and helpers among them do not
        // answer. Who waits asks twice as many, so as not to ask again.
        let k = if waited { 2 * k } else { k };
        let arrivals = check.map_or(u64::MAX, |(_, arrivals)| arrivals);
        let helpers = self.pick_helpers(k, self.config.controls, target, arrivals);
        if check.is_some_and(|(need, _)| helpers.len() < need) && self.others_to_hear() {
            // Too few to conclude anything: the verdict stays due, and the
            // check starts again at the next round.
            self.probes.remove(&seq);
            if let Some(s) = self.suspects.get_mut(&target) {
                s.checking = false;
            }
            return;
        }
        // Nobody was heard since the ping: either this member is cut off,
        // or many others are gone. The one heard last can tell, and is asked
        // besides the helpers. It may find the target alive, but as it is
        // not drawn at random, its nack does not count against the target.
        let mut besides = None;
        if check.is_none()
            && self.last_fresh < sent
            && let Some(last) = self.last_heard
            && last != target
            && !helpers.contains(&last)
            && self
                .members
                .get(&last)
                .is_some_and(|r| r.status == Status::Alive)
        {
            besides = Some(last);
        }
        if helpers.is_empty() {
            // Nobody to compare with: own rounds only.
            if let Some(p) = self.probes.remove(&seq) {
                self.count_unanswered(p.sent, true);
            }
            let misses = self.alone.entry(target).or_default();
            *misses += 1;
            if *misses >= self.config.alone_misses {
                self.alone.remove(&target);
                self.miss(target, true);
            }
            return;
        }
        let mut vouching = BTreeSet::new();
        for &helper in helpers.iter().chain(&besides) {
            // A target that this member suspects comes first, so that the
            // answer brings back its refutation.
            let suspicion = self
                .members
                .get(&target)
                .filter(|r| r.status == Status::Suspect)
                .map(|r| self.update_of(target, r));
            let gossip = self.gossip_after(suspicion.into_iter().collect(), Some(helper));
            self.send(
                helper,
                Message::PingReq {
                    heartbeat: 0,
                    seq,
                    target,
                    target_addr: target_addr.clone(),
                    gossip,
                },
            );
            if besides != Some(helper) && self.vouches(helper) {
                vouching.insert(helper);
            }
        }
        let need = self.config.controls.min(helpers.len());
        let need = check.map_or(need, |(witnesses, _)| need.max(witnesses));
        // Helpers nack within two of their rounds; the nacks then travel.
        let base_give_up = self.round + NACK_ROUNDS + 1;
        let give_up = base_give_up + u64::from(self.health);
        if let Some(p) = self.probes.get_mut(&seq) {
            p.indirect = Some(Indirect {
                helpers: helpers.into_iter().collect(),
                nacks: BTreeSet::new(),
                need,
                check: check.is_some(),
                vouching,
                give_up,
                base_give_up,
                counted: false,
            });
        }
    }

    /// Removes probe `seq`, keeping what a late direct ack needs if the
    /// direct phase is over.
    pub(super) fn end_probe(&mut self, seq: u64) -> Option<Probe> {
        let p = self.probes.remove(&seq)?;
        if p.indirect.is_some() {
            self.ended.insert(seq, (p.target, p.sent));
        }
        Some(p)
    }

    /// Probe `seq` got neither an ack nor enough nacks: it accuses nobody.
    /// Missing nacks from helpers that vouch for this member point at its
    /// own links or processing, and count against its health.
    fn inconclusive(&mut self, seq: u64) {
        self.count_once(seq);
        let Some(p) = self.end_probe(seq) else {
            return;
        };
        let missing = p.indirect.map_or(0, |ind| {
            ind.vouching
                .iter()
                .filter(|h| !ind.nacks.contains(h))
                .count()
        });
        self.adjust_health((missing as i32).max(1));
        // A check of an unconfirmed suspect that ended inconclusive is
        // tried again: the verdict waits for a check that concludes.
        if self.suspects.get(&p.target).is_some_and(|s| s.checking)
            && !self.urgent.contains(&p.target)
        {
            self.urgent.push_back(p.target);
        }
    }

    /// Counts probe `seq`, whose helpers had their time, as unanswered if
    /// nobody was heard since its ping, unless it counted already.
    fn count_once(&mut self, seq: u64) {
        let Some(p) = self.probes.get_mut(&seq) else {
            return;
        };
        let sent = p.sent;
        if let Some(ind) = &mut p.indirect {
            if ind.counted {
                return;
            }
            ind.counted = true;
        }
        self.count_unanswered(sent, false);
    }

    /// A probe sent in round `sent` ended without an ack: nobody answered it
    /// unless a fresh heartbeat came since, such as one helper's nack.
    /// `alone`: it was a direct probe, with no helper to ask.
    fn count_unanswered(&mut self, sent: u64, alone: bool) {
        if self.last_fresh < sent {
            self.unanswered = self.unanswered.saturating_add(1);
            self.missed = self.missed.saturating_add(u32::from(alone));
        }
    }

    /// The target of probe `seq` answered, or was heard from.
    pub(super) fn answered(&mut self, seq: u64) {
        let Some(p) = self.end_probe(seq) else {
            return;
        };
        self.adjust_health(-1);
        self.alone.remove(&p.target);
        // The suspect answered: it is alive, whatever the gossip says.
        if let Some(s) = self.suspects.get_mut(&p.target) {
            s.restart();
        }
    }

    /// Starts this round's probes: one out of turn, of a suspect this member
    /// checks or observes, and the regular one from the round-robin list
    /// when it is due. A member is never probed twice at once. The local
    /// health score spaces the regular probes, but not after a whole round
    /// in which nobody was heard: then they come at the pace of a healthy
    /// member, so that one cut off finds it out as soon.
    pub(super) fn start_probes(&mut self) {
        if let Some(target) = self.next_urgent().or_else(|| self.next_confirm()) {
            self.probe(target, false);
        }
        let quiet = self.round > self.last_fresh + 1 && self.round > self.probed;
        if self.round >= self.next_probe || quiet {
            self.probed = self.round;
            self.next_probe = self.round + 1 + u64::from(self.health);
            if let Some(target) = self.next_target() {
                self.probe(target, false);
            }
        }
    }

    /// The running suspicions that a probe of `target` puts to it, up to
    /// [`QUESTIONS`], those put longest ago first. Only those that this
    /// member no longer passes on as a rumor: the rumor itself asks while
    /// it runs. So with `k` of them, each is put to the member probed at
    /// least once every `ceil(k / QUESTIONS)` probes, and one that holds the
    /// suspect's newer record answers with it (`corrections`): a refutation
    /// reaches those that accused, not only those it meets by chance. Each
    /// carries an accuser of the suspicion, as its rumor does.
    fn questions(&mut self, target: WorkerId) -> Vec<Update> {
        let round = self.round;
        let mut running: Vec<(u64, WorkerId)> = (self.suspects.iter())
            .filter(|&(&id, _)| id != target && self.rumors.class_of(id).is_none())
            .map(|(&id, s)| (s.put, id))
            .collect();
        running.sort_unstable();
        running.truncate(QUESTIONS);
        let mut questions = Vec::with_capacity(running.len());
        for (_, id) in running {
            let s = self.suspects.get_mut(&id).expect("running");
            s.put = round;
            let accuser = s.accusers.first().copied();
            if let Some(r) = self.members.get(&id) {
                questions.push(Update {
                    accuser,
                    ..self.update_of(id, r)
                });
            }
        }
        questions
    }

    /// Probes `target`, unless a probe of it runs; `waited` when this
    /// member waits for an answer of it.
    pub(super) fn probe(&mut self, target: WorkerId, waited: bool) {
        if let Some(p) = self.probes.values_mut().find(|p| p.target == target) {
            p.waited |= waited;
            return;
        }
        let seq = self.next_seq();
        let questions = self.questions(target);
        let gossip = self.gossip_after(questions, Some(target));
        let digest = self.digest;
        self.send(
            target,
            Message::Ping {
                heartbeat: 0,
                seq,
                target,
                digest,
                gossip,
            },
        );
        let base = self.rounds_of(target);
        self.probes.insert(
            seq,
            Probe {
                target,
                sent: self.round,
                due: self.round + u64::from(base + self.health),
                base_due: self.round + u64::from(base),
                waited,
                indirect: None,
            },
        );
    }

    /// Sends the nacks that are due: helpers whose ping got no ack within a
    /// full round of their own.
    pub(super) fn send_nacks(&mut self) {
        let round = self.round;
        let due: Vec<(WorkerId, u64)> = self
            .forwards
            .values_mut()
            .filter(|f| !f.nacked && round >= f.received + NACK_ROUNDS)
            .map(|f| {
                f.nacked = true;
                (f.requester, f.seq)
            })
            .collect();
        for (requester, seq) in due {
            self.send(requester, Message::Nack { heartbeat: 0, seq });
        }
    }

    pub(super) fn adjust_health(&mut self, delta: i32) {
        if self.config.awareness() {
            let max = self.config.awareness_max as i64 - 1;
            self.health = (self.health as i64 + delta as i64).clamp(0, max) as u32;
        }
    }

    /// The direct phase for a member of `cluster`, before the local health
    /// score: configured, learned, or the default.
    pub(super) fn base_rounds(&self, cluster: &str) -> u32 {
        if let Some(&r) = self.config.cluster_rounds.get(cluster) {
            return r.max(1);
        }
        match self.rtt.get(cluster) {
            Some(r) if self.config.learn_rounds => r
                .rounds()
                .clamp(self.config.probe_rounds, self.config.max_probe_rounds),
            _ => self.config.probe_rounds,
        }
    }

    /// The direct phase for member `id`, before the local health score.
    fn rounds_of(&self, id: WorkerId) -> u32 {
        self.base_rounds(self.cluster_of(id))
    }

    /// Adds a sample for `id`'s cluster: an ack that took `rounds` rounds.
    pub(super) fn learn_rounds(&mut self, id: WorkerId, rounds: u64) {
        if !self.config.learn_rounds {
            return;
        }
        let sample = rounds as f64;
        let key = self.members.get(&id).map_or("", |r| cluster(&r.meta));
        match self.rtt.get_mut(key) {
            Some(r) => r.add(sample),
            None => {
                let key = key.to_string();
                self.rtt.insert(key, Rtt::new(sample));
            }
        }
    }

    /// The cluster of member `id`, "" if it has none or is unknown.
    fn cluster_of(&self, id: WorkerId) -> &str {
        self.members.get(&id).map_or("", |r| cluster(&r.meta))
    }

    /// Whether probing follows clusters: cluster awareness is on and this member
    /// has a cluster.
    fn clustered(&self) -> bool {
        self.config.cluster_aware && self.meta.contains_key(CLUSTER_KEY)
    }

    /// Whether a member belongs to the remote ring: probing follows clusters
    /// and the member is not in this member's cluster.
    fn is_remote(&self, r: &Record) -> bool {
        self.clustered() && r.meta.get(CLUSTER_KEY) != self.meta.get(CLUSTER_KEY)
    }

    /// Whether a missing nack from `helper` counts against this member's
    /// health: always without cluster awareness, otherwise only from helpers
    /// in its own cluster. A helper in another cluster may be cut off together
    /// with the target, so its silence says nothing about this member.
    fn vouches(&self, helper: WorkerId) -> bool {
        !self.clustered()
            || self
                .members
                .get(&helper)
                .is_some_and(|r| !self.is_remote(r))
    }

    /// Up to `count` alive members to probe `target` indirectly. Without
    /// cluster awareness, any. With it, for a target in another cluster: up to
    /// `count - controls` from the target's cluster, which reach it over short
    /// links, and the rest from this member's own cluster, which answer
    /// whether or not the target's whole cluster is gone; for a target in
    /// this member's cluster, members of that cluster. Any other members fill up
    /// the rest.
    ///
    /// Only members that entered the view by arrival `arrivals` count.
    fn pick_helpers(
        &mut self,
        count: usize,
        controls: usize,
        target: WorkerId,
        arrivals: u64,
    ) -> Vec<WorkerId> {
        let alive = |id: WorkerId, r: &Record| {
            id != target && r.status == Status::Alive && r.arrival <= arrivals
        };
        let target_cluster = self
            .members
            .get(&target)
            .and_then(|r| r.meta.get(CLUSTER_KEY))
            .filter(|_| self.config.cluster_aware)
            .cloned();
        let mut rng = self.stream(Purpose::ProbeHelpers);
        let Some(ts) = target_cluster else {
            return sample(&self.members, &mut rng, count, alive);
        };
        let mine = self.meta.get(CLUSTER_KEY).cloned();
        let mut picked = if let Some(mine) = mine.as_ref().filter(|m| **m != ts) {
            let near = count.saturating_sub(controls);
            let mut picked = sample(&self.members, &mut rng, near, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(&ts)
            });
            let want = count - picked.len();
            picked.extend(sample(&self.members, &mut rng, want, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(mine)
            }));
            picked
        } else {
            sample(&self.members, &mut rng, count, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(&ts)
            })
        };
        if picked.len() < count {
            let want = count - picked.len();
            let taken = picked.clone();
            picked.extend(sample(&self.members, &mut rng, want, |id, r| {
                alive(id, r) && !taken.contains(&id)
            }));
        }
        picked
    }

    /// A suspect this member observes, to be probed out of turn: it is
    /// still suspected, and this member has not accused it itself.
    fn next_confirm(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.confirm.pop_front() {
            if self
                .suspects
                .get(&id)
                .is_some_and(|s| !s.checking && !s.accusers.contains(&self.id))
            {
                return Some(id);
            }
        }
        None
    }

    /// A member that hears of a new suspicion probes the suspect out of
    /// turn if it is one of the suspect's observers. Each suspicion thus
    /// gets `K` extra probes in all, from the same members on every view,
    /// whatever the size of the cluster, and never a flood of pings at
    /// one member.
    pub(super) fn maybe_observe(&mut self, id: WorkerId) {
        if self.observers_of(id).contains(&self.id) {
            self.confirm.push_back(id);
        }
    }

    /// A suspect whose progress ran out unconfirmed, to be probed out of
    /// turn.
    pub(super) fn next_urgent(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.urgent.pop_front() {
            if self.suspects.get(&id).is_some_and(|s| s.checking) {
                return Some(id);
            }
        }
        None
    }

    /// The next member to probe. Without cluster awareness, from one
    /// shuffled round-robin list of all members: each member is probed
    /// once per pass. With it, from
    /// two such lists, one of this member's cluster and one of the others,
    /// alternating so that a share `cross_cluster_share` of probes crosses
    /// clusters. When one list is empty, the other is used.
    fn next_target(&mut self) -> Option<WorkerId> {
        if !self.clustered() {
            return self.next_in(false);
        }
        self.cross_credit += self.config.cross_cluster_share.clamp(0.0, 1.0);
        let remote = self.cross_credit >= 1.0;
        if remote {
            self.cross_credit -= 1.0;
        }
        self.next_in(remote).or_else(|| self.next_in(!remote))
    }

    /// The next target from the remote or the local ring, rebuilding it
    /// with a new shuffle when a pass is over.
    fn next_in(&mut self, remote: bool) -> Option<WorkerId> {
        let fits = |m: &Self, r: &Record| r.status.in_view() && m.is_remote(r) == remote;
        loop {
            let ring = if remote { &self.remote } else { &self.local };
            if ring.pos >= ring.order.len() {
                let mut order: Vec<WorkerId> = self
                    .members
                    .iter()
                    .filter(|(_, r)| fits(self, r))
                    .map(|(&id, _)| id)
                    .collect();
                self.stream(Purpose::ProbeRing).shuffle(&mut order);
                let empty = order.is_empty();
                let ring = if remote {
                    &mut self.remote
                } else {
                    &mut self.local
                };
                *ring = Ring { order, pos: 0 };
                if empty {
                    return None;
                }
            }
            let ring = if remote {
                &mut self.remote
            } else {
                &mut self.local
            };
            let id = ring.order[ring.pos];
            ring.pos += 1;
            if self.members.get(&id).is_some_and(|r| fits(self, r)) {
                return Some(id);
            }
        }
    }

    /// Puts a member that entered the view at a random place in the rest of
    /// the current pass of its ring.
    pub(super) fn add_to_order(&mut self, id: WorkerId) {
        let remote = self.members.get(&id).is_some_and(|r| self.is_remote(r));
        let mut rng = self.stream(Purpose::ProbeInsert);
        let ring = if remote {
            &mut self.remote
        } else {
            &mut self.local
        };
        ring.order.push(id);
        let last = ring.order.len() - 1;
        let j = ring.pos + rng.index(ring.order.len() - ring.pos);
        ring.order.swap(j, last);
    }

    /// Up to `count` distinct random members that are alive (not suspected),
    /// never `except`.
    pub(super) fn pick_alive(&mut self, count: usize, except: Option<WorkerId>) -> Vec<WorkerId> {
        let mut rng = self.stream(Purpose::Peers);
        sample(&self.members, &mut rng, count, |id, r| {
            r.status == Status::Alive && Some(id) != except
        })
    }
}

/// Whether member `me`, in a view of `n` members, is one of the about `k`
/// that try lost member `id` again: those whose fixed hash with `id` falls
/// in the lowest `k / n` of its range. In a view of `k` members or fewer,
/// every member does.
pub(super) fn tries(me: WorkerId, id: WorkerId, k: usize, n: usize) -> bool {
    let n = n.max(1) as u64;
    let k = k.max(1) as u64;
    k >= n || mix(mix(id) ^ me) < (u64::MAX / n).saturating_mul(k)
}
