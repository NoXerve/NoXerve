//! The settings of a member, counted in its own rounds, and the bounds
//! derived from them.

use std::collections::BTreeMap;

/// Tuning, in rounds of the member's own loop and in counts of messages.
/// The defaults suit a local network or a data centre at one round per
/// second; local health awareness and cluster awareness make them hold on
/// slow members and between distant clusters too.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// How many members are asked to probe indirectly (`k`): the
    /// helpers of a rank probe. Also the number of members a leaving
    /// member tells directly. Default 3.
    pub indirect_checks: usize,
    /// How many helpers must answer with a nack, while the target does not
    /// answer, for the target to miss the probe: the controls of a rank
    /// probe. At most `indirect_checks`; fewer are needed when fewer
    /// helpers exist. Default 2.
    pub controls: usize,
    /// How many rounds a direct ack may take before the probe asks
    /// helpers, for a cluster with no learned round trips (or with
    /// `learn_rounds` off). 1: the ack is due before the prober's next
    /// round. Default 1.
    pub probe_rounds: u32,
    /// Learn per cluster how many rounds an ack takes, from the answered
    /// direct probes: a smoothed count and its mean deviation, as TCP
    /// estimates round trips, giving `ceil(srtt + 4 × rttvar)`
    /// rounds, between `probe_rounds` and `max_probe_rounds`. Members
    /// without a cluster share one estimate. Default on.
    pub learn_rounds: bool,
    /// The most rounds a learned direct phase lasts. Default 4.
    pub max_probe_rounds: u32,
    /// Fixed direct phases for some clusters, in rounds, used instead of
    /// learned ones. Default none.
    pub cluster_rounds: BTreeMap<String, u32>,
    /// The observers of a member (`K`): the members ranked first for it by
    /// a fixed hash of both ids. When it is suspected, its observers probe
    /// it out of turn, and every accuser sends its accusation to them.
    /// Default 5.
    pub observers: usize,
    /// How many members must accuse the same incarnation for a suspicion to
    /// be confirmed (`H`), the first accuser included. Fewer are needed in
    /// views too small to produce them. Default 3.
    pub confirmations: usize,
    /// The progress a confirmed suspicion waits for before its verdict, in
    /// rounds of this member with a fresh heartbeat from another member,
    /// is `suspicion_mult × max(1, log10 n)`. Default 4: 8 rounds with 100
    /// members, 12 with 1000.
    pub suspicion_mult: u32,
    /// A suspicion nobody confirms waits `suspicion_max_mult` times as long.
    /// In between, the wait falls logarithmically with the confirmations.
    /// Default 6.
    pub suspicion_max_mult: u32,
    /// The fresh heartbeats counted toward a verdict must come from at least
    /// this many distinct members other than the suspect (`Q`). Fewer are
    /// needed in small views, where a majority is enough: see
    /// [`witnesses_in`](Self::witnesses_in). Default 3.
    pub witnesses: usize,
    /// Each member sends a rumor at most
    /// `retransmit_mult × ceil(log10(n + 1))` times.
    /// Default 4: 12 times with 100 members, 16 with 1000.
    pub retransmit_mult: u32,
    /// The most updates piggybacked on one message. Default 16.
    pub max_piggyback: usize,
    /// Rounds between two full-list exchanges with a random member. Above
    /// 32 members it is multiplied by `ceil(log2(n / 32))`, so the cost per
    /// member stays modest as lists grow. Default 30.
    pub sync_rounds: u32,
    /// When every probe exchange for this many rounds showed a peer with a
    /// different member list (by digest), exchange full lists with that
    /// peer. A single change spreads by gossip well within it; a burst of
    /// joins does not. At most one such exchange per member per
    /// `repair_rounds`. Default 5.
    pub repair_rounds: u32,
    /// How many rounds a newcomer waits for an answer before it sends its
    /// join to the same address again. It tries the next address only once
    /// that one is unreachable. Default 1.
    pub join_rounds: u32,
    /// Records of dead and left members are kept until this member has
    /// observed this many fresh heartbeats since, so that stale gossip
    /// cannot bring them back. Default 240.
    pub tombstone_heartbeats: u64,
    /// A worker that this member held in its view and then saw declared
    /// dead is **lost**: about `observers` of the workers in each view
    /// try it again once every `rejoin_rounds` of their own rounds, so
    /// that two sides of a partition that declared each other dead find
    /// each other once it heals. Each member makes at most one such
    /// attempt per round. Default 10.
    pub rejoin_rounds: u32,
    /// How many of its own rounds a member remembers a lost worker, if it
    /// does not come back. A partition that lasts longer heals only
    /// through the workers that remember the other side longer, or a
    /// restart. Default 3600.
    pub lost_rounds: u64,
    /// Local health awareness: one more than the highest
    /// local health score. Each point of the score makes the member probe
    /// one round less often and wait one more round for direct acks and
    /// for nacks. An inconclusive probe raises the score by the number of
    /// helpers in this member's own cluster that did not answer (at least 1),
    /// a refuted suspicion about this member raises it by 1, and every
    /// answered probe lowers it by 1. 1 turns local health awareness off.
    /// Default 8.
    pub awareness_max: u32,
    /// A member whose own probes went unanswered this many times in a row,
    /// by the target and by every helper, while others are in its view and
    /// no fresh heartbeat came from any of them, is degraded. It counts
    /// probes and not rounds: a member that probes less often, because its
    /// health is low, hears less from others that are well. Default 3.
    pub degraded_probes: u32,
    /// With nobody but the target to compare with, a target that missed
    /// this many direct probes in a row is suspected. Default 3.
    pub alone_misses: u32,
    /// Cluster-aware probing, for members whose metadata names a cluster
    /// ([`CLUSTER_KEY`](crate::CLUSTER_KEY)): most probes go to members of the same cluster, a share
    /// `cross_cluster_share` to members of other clusters, and an indirect probe
    /// of a member in another cluster asks helpers from that cluster and, as
    /// controls, from this member's own. Default on.
    pub cluster_aware: bool,
    /// The share of probes sent to members of other clusters, from 0 to 1.
    /// Probes alternate deterministically, so with 0.25 every fourth probe
    /// crosses clusters. Each member is still probed about once per round on
    /// average; a member whose whole cluster fails is probed from outside
    /// about `cross_cluster_share` times per round. 0 means clusters never probe
    /// each other, which leaves failures of a whole cluster undetected.
    /// Default 0.25.
    pub cross_cluster_share: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            indirect_checks: 3,
            controls: 2,
            probe_rounds: 1,
            learn_rounds: true,
            max_probe_rounds: 4,
            cluster_rounds: BTreeMap::new(),
            observers: 5,
            confirmations: 3,
            suspicion_mult: 4,
            suspicion_max_mult: 6,
            witnesses: 3,
            retransmit_mult: 4,
            max_piggyback: 16,
            sync_rounds: 30,
            repair_rounds: 5,
            join_rounds: 1,
            tombstone_heartbeats: 240,
            rejoin_rounds: 10,
            lost_rounds: 3600,
            awareness_max: 8,
            degraded_probes: 3,
            alone_misses: 3,
            cluster_aware: true,
            cross_cluster_share: 0.25,
        }
    }
}

impl Config {
    /// The defaults with local health awareness, cluster awareness and learned
    /// rounds all off. For comparisons.
    pub fn uniform() -> Self {
        Self {
            awareness_max: 1,
            cluster_aware: false,
            learn_rounds: false,
            ..Self::default()
        }
    }

    /// The rounds with others' progress a fully confirmed suspicion waits
    /// for, in a view of `n` members.
    pub fn suspicion_rounds(&self, n: usize) -> u64 {
        let units = self.suspicion_mult as f64 * (n.max(1) as f64).log10().max(1.0);
        (units.ceil() as u64).max(1)
    }

    /// The rounds with others' progress a suspicion waits for after
    /// `confirmations` accusers besides the first, in a view of `n`
    /// members.
    pub fn suspicion_rounds_after(&self, n: usize, confirmations: usize) -> u64 {
        let min = self.suspicion_rounds(n);
        let max = min * u64::from(self.suspicion_max_mult.max(1));
        let k = self.confirmations_in(n).saturating_sub(1);
        if k == 0 || confirmations >= k {
            return min;
        }
        let fraction = ((confirmations + 1) as f64).ln() / ((k + 1) as f64).ln();
        let wait = max as f64 - (max - min) as f64 * fraction;
        (wait.ceil() as u64).clamp(min, max)
    }

    /// The accusers that confirm a suspicion in a view of `n` members:
    /// `confirmations`, or everyone but the suspect in a smaller view.
    pub fn confirmations_in(&self, n: usize) -> usize {
        self.confirmations.min(n.saturating_sub(1)).max(1)
    }

    /// The distinct members whose fresh heartbeats a verdict needs, in a
    /// view of `n` members: `witnesses`, but never more than half of the
    /// view, nor than everyone but this member and the suspect. In a small
    /// view they are a majority together with this member. So the members
    /// that are left decide if they are a majority, however many are lost at
    /// the same moment, and a member or a few that are cut off decide
    /// nothing. 0 means that this member's own rounds count instead.
    pub fn witnesses_in(&self, n: usize) -> usize {
        self.witnesses.min(n / 2).min(n.saturating_sub(2))
    }

    /// How often each member sends one rumor, in a view of `n` members.
    pub fn retransmit_limit(&self, n: usize) -> u32 {
        let log = ((n + 1) as f64).log10().ceil() as u32;
        (self.retransmit_mult * log).max(1)
    }

    /// The rounds between full-list exchanges in a view of `n` members.
    pub fn sync_rounds_for(&self, n: usize) -> u32 {
        let scale = if n <= 32 {
            1
        } else {
            ((n as f64 / 32.0).log2().ceil() as u32).max(1)
        };
        self.sync_rounds.max(1) * scale
    }

    /// Whether local health awareness is on.
    pub(super) fn awareness(&self) -> bool {
        self.awareness_max > 1
    }
}
