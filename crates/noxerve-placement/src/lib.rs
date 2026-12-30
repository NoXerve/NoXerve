//! Deterministic, coordinator-free placement.
//!
//! Every worker that holds the same [`GroupSalt`] and the same [`View`]
//! computes the same answer to "which workers are responsible for this key?"
//! without sending a single message.
//!
//! It uses rendezvous (highest-random-weight) hashing: each worker gets a pseudo-random score per key and the top `k`
//! win. Adding or removing one worker only moves the keys that worker wins or
//! loses, and the result never contains duplicates.
//!
//! Nodes differ: some have a GPU, more memory or a disk, and they sit at
//! different clusters. [`place_on`] first keeps the nodes whose [`Profile`]
//! meets the [`Needs`], then ranks them by *weighted* rendezvous hashing, so
//! a node with weight 2 wins about twice as many keys as one with weight 1.
//! [`prefer_cluster`] moves same-cluster nodes to the front of a ranking.
//!
//! The [`fanout`] module computes broadcast trees the same way: every member
//! derives the same tree for a message from the view, the sender and a
//! message key, and [`fanout::relay`] delivers and repairs broadcasts along
//! it.
//!
//! The [`balance`] module adds load to the choice of a worker for one call:
//! rendezvous hashing with bounded loads for a call with a key, which keeps
//! the ranking's first member unless it is overloaded, and the power of two
//! choices over a peak-EWMA cost for a call without one. Each caller
//! decides from the load it observes itself.
//!
//! The [`relays`] module orders the members that may pass a stream on to
//! a member a worker cannot link to, by the same scores and the links that
//! members list.
//!
//! The [`tries`] module keeps the attempts of one call, the workers it
//! tried, which attempts count, and what they say of its outcome.
//!
//! The [`draw`] module makes every random choice a function of a group's
//! seed and the position of the computation that draws it: a call's
//! request id, or a worker's own round. A retried or replayed call draws
//! the same numbers, whatever else ran at the same time.
//!
//! Placement assumes everyone agrees on the membership. That agreement is the
//! [`View`]: an epoch number plus the member list. Producing views is the job
//! of membership (gossip), not of this crate. There is no coordinator or
//! master group: every worker computes every answer itself.

#![forbid(unsafe_code)]
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod balance;
pub mod draw;
pub mod fanout;
pub mod hierarchy;
mod rank;
pub mod relays;
pub mod select;
pub mod tries;

use std::sync::Arc;

use rank::{Scorer, first};

/// Identifies a worker: derived from its peer ID, unique across a deployment.
pub type WorkerId = u64;

/// A group's placement salt, shared by every worker of the group.
///
/// Two groups with different salts place the same keys differently. It is
/// not a security boundary.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GroupSalt([u8; 32]);

impl GroupSalt {
    /// Derives a salt from arbitrary seed material.
    pub fn derive(seed_material: &[u8]) -> Self {
        Self(blake3::derive_key(
            "noxerve 2026 cluster salt",
            seed_material,
        ))
    }

    /// Uses 32 bytes directly.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn score(&self, domain: &[u8], key: &[u8], worker: WorkerId) -> [u8; 32] {
        Scorer::new(self, domain, key).score(worker)
    }
}

impl std::fmt::Debug for GroupSalt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupSalt(..)")
    }
}

/// An agreed membership: which workers exist, as of which epoch.
///
/// Every deterministic computation takes a view as input, so two workers
/// that disagree can at least tell that they disagree (different epochs).
/// A clone shares the member list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    epoch: u64,
    members: Arc<[WorkerId]>,
}

impl View {
    /// Creates a view. Members are sorted and deduplicated.
    pub fn new(epoch: u64, members: impl IntoIterator<Item = WorkerId>) -> Self {
        let mut members: Vec<_> = members.into_iter().collect();
        members.sort_unstable();
        members.dedup();
        Self {
            epoch,
            members: members.into(),
        }
    }

    /// The epoch number. Strictly increases with every membership change.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The members, sorted.
    pub fn members(&self) -> &[WorkerId] {
        &self.members
    }

    /// Whether `worker` is a member.
    pub fn contains(&self, worker: WorkerId) -> bool {
        self.members.binary_search(&worker).is_ok()
    }
}

/// Returns the `k` distinct members of `view` responsible for `key`, best
/// first. Returns fewer than `k` if the view is smaller than `k`.
///
/// `domain` separates independent uses (task placement, replica sets,
/// variable homes...) so they do not all land on the same workers.
pub fn place(salt: &GroupSalt, view: &View, domain: &[u8], key: &[u8], k: usize) -> Vec<WorkerId> {
    let mut scorer = Scorer::new(salt, domain, key);
    // Highest score wins; ties are impossible in practice but broken by id.
    let scored = view.members.iter().map(|&w| (scorer.score(w), w));
    first(scored, k).into_iter().map(|(_, w)| w).collect()
}

/// What a node (a machine) offers, as its host states it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    /// Relative capacity; a node with weight 2 wins about twice as many keys
    /// as a node with weight 1. Weight 0 means the node takes no placed work.
    pub weight: u32,
    /// The cluster the node belongs to (a home, a rack, a building). Used for preference,
    /// never for correctness.
    pub cluster: Option<String>,
    /// Features the node has, such as `gpu` or `always-on`.
    pub features: std::collections::BTreeSet<String>,
    /// Amounts the node has, such as `ram-mb` or `vram-mb`.
    pub amounts: std::collections::BTreeMap<String, u64>,
}

/// What a piece of work needs from a node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Features the node must have.
    pub features: std::collections::BTreeSet<String>,
    /// Amounts the node must have at least.
    pub at_least: std::collections::BTreeMap<String, u64>,
}

impl Needs {
    /// Whether `profile` meets these needs. A node with weight 0 never does.
    pub fn met_by(&self, profile: &Profile) -> bool {
        profile.weight > 0
            && self.features.iter().all(|f| profile.features.contains(f))
            && self
                .at_least
                .iter()
                .all(|(name, min)| profile.amounts.get(name).is_some_and(|have| have >= min))
    }
}

/// Places `key` on the `k` best nodes among those whose profile meets
/// `needs`, by weighted rendezvous hashing.
///
/// With equal weights the order is the same as [`place`]'s. The arithmetic is
/// integer-only (a fixed-point logarithm), so every implementation on every
/// platform computes the same ranking.
///
/// Node identifiers should be distinct. A node given more than once is
/// ranked by its best entry among those that meet `needs`, and returned
/// once.
pub fn place_on<'a>(
    salt: &GroupSalt,
    nodes: impl IntoIterator<Item = (WorkerId, &'a Profile)>,
    needs: &Needs,
    domain: &[u8],
    key: &[u8],
    k: usize,
) -> Vec<WorkerId> {
    let mut scorer = Scorer::new(salt, domain, key);
    let mut scored: Vec<(u128, [u8; 32], WorkerId)> = nodes
        .into_iter()
        .filter(|(_, p)| needs.met_by(p))
        .map(|(w, p)| {
            let score = scorer.score(w);
            (weighted_score(&score, u64::from(p.weight)), score, w)
        })
        .collect();
    scored.sort_unstable_by(|a, b| b.cmp(a));
    // Keep each node's best entry: its first in ranked order.
    let mut seen = std::collections::BTreeSet::new();
    scored
        .into_iter()
        .filter(|s| seen.insert(s.2))
        .take(k)
        .map(|(_, _, w)| w)
        .collect()
}

/// Moves the nodes at `cluster` to the front of `ranked`, keeping the order
/// within each part. `cluster_of` tells where each node is.
pub fn prefer_cluster(
    ranked: Vec<WorkerId>,
    cluster: &str,
    cluster_of: impl Fn(WorkerId) -> Option<String>,
) -> Vec<WorkerId> {
    let (mut near, far): (Vec<_>, Vec<_>) = ranked
        .into_iter()
        .partition(|&w| cluster_of(w).as_deref() == Some(cluster));
    near.extend(far);
    near
}

/// Weighted rendezvous score: `weight / -log2(h)`, where `h` in (0, 1) is the
/// first 64 bits of the hash. Larger wins. `-log2(h)` is computed in 32.32
/// fixed point, so the result is exact and portable. A node's weight is 32
/// bits; a cluster's, the sum of its members', may need 64.
pub(crate) fn weighted_score(hash: &[u8; 32], weight: u64) -> u128 {
    (u128::from(weight) << 64) / u128::from(neg_log2_fixed(score_h(hash)))
}

/// `h`: the first 64 bits of a score, with the lowest bit set.
pub(crate) fn score_h(hash: &[u8; 32]) -> u64 {
    u64::from_be_bytes(hash[..8].try_into().expect("8 bytes")) | 1
}

/// `-log2(h / 2^64)` for `h` in `1..2^64`, in 32.32 fixed point. Always > 0.
pub(crate) fn neg_log2_fixed(h: u64) -> u64 {
    const FRAC_BITS: u32 = 32;
    let int_part = 63 - h.leading_zeros(); // floor(log2 h), 0..=63
    // Mantissa h / 2^int_part in [1, 2), as Q2.62.
    let mut x: u128 = ((h as u128) << 62) >> int_part;
    let one: u128 = 1 << 62;
    let mut frac: u64 = 0;
    for bit in (0..FRAC_BITS).rev() {
        x = (x * x) >> 62;
        if x >= 2 * one {
            x >>= 1;
            frac |= 1 << bit;
        }
    }
    // log2 h = int_part + frac / 2^32, and -log2(h / 2^64) = 64 - log2 h.
    ((64 - int_part as u64) << FRAC_BITS) - frac
}

#[cfg(test)]
mod tests {
    use super::*;

    fn salt() -> GroupSalt {
        GroupSalt::derive(b"test deployment")
    }

    #[test]
    fn deterministic_and_distinct() {
        let view = View::new(1, 1..=10);
        let a = place(&salt(), &view, b"task", b"13100", 4);
        let b = place(&salt(), &view, b"task", b"13100", 4);
        assert_eq!(a, b);
        assert_eq!(a.len(), 4);
        let mut sorted = a.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 4, "no duplicates");
    }

    #[test]
    fn small_view_returns_everyone() {
        let view = View::new(1, [7, 3]);
        assert_eq!(place(&salt(), &view, b"d", b"k", 5).len(), 2);
    }

    #[test]
    fn removing_a_worker_only_moves_its_keys() {
        let before = View::new(1, 1..=20);
        let after = View::new(2, (1..=20).filter(|&w| w != 7));
        for i in 0..2000u32 {
            let key = i.to_be_bytes();
            let old = place(&salt(), &before, b"task", &key, 1)[0];
            let new = place(&salt(), &after, b"task", &key, 1)[0];
            if old != 7 {
                assert_eq!(old, new, "key {i} moved although its owner stayed");
            }
        }
    }

    #[test]
    fn load_is_roughly_even() {
        let view = View::new(1, 1..=8);
        let mut counts = [0usize; 9];
        for i in 0..8000u32 {
            counts[place(&salt(), &view, b"task", &i.to_be_bytes(), 1)[0] as usize] += 1;
        }
        for &c in &counts[1..] {
            assert!((700..1300).contains(&c), "uneven load: {counts:?}");
        }
    }

    fn profile(weight: u32, features: &[&str], ram: u64, cluster: &str) -> Profile {
        Profile {
            weight,
            cluster: Some(cluster.into()),
            features: features.iter().map(|f| f.to_string()).collect(),
            amounts: [("ram-mb".to_string(), ram)].into(),
        }
    }

    #[test]
    fn fixed_point_log_is_exact_enough() {
        // h = 2^63 is one half: -log2 = 1.
        assert_eq!(neg_log2_fixed(1 << 63), 1 << 32);
        // h = 2^62 is one quarter: -log2 = 2.
        assert_eq!(neg_log2_fixed(1 << 62), 2 << 32);
        // h = 3 * 2^62 is three quarters: -log2 = 0.415037...
        let v = neg_log2_fixed(3 << 62) as f64 / (1u64 << 32) as f64;
        assert!((v - 0.415_037_499).abs() < 1e-8, "{v}");
    }

    #[test]
    fn equal_weights_match_plain_rendezvous() {
        let view = View::new(1, 1..=30);
        let p = profile(1, &[], 0, "a");
        for i in 0..500u32 {
            let key = i.to_be_bytes();
            let plain = place(&salt(), &view, b"task", &key, 3);
            let weighted = place_on(
                &salt(),
                view.members().iter().map(|&w| (w, &p)),
                &Needs::default(),
                b"task",
                &key,
                3,
            );
            assert_eq!(plain, weighted, "key {i}");
        }
    }

    #[test]
    fn weights_shift_load_proportionally() {
        let heavy = profile(3, &[], 0, "a");
        let light = profile(1, &[], 0, "a");
        let nodes = [(1, &heavy), (2, &light), (3, &light)];
        let mut wins = [0usize; 4];
        for i in 0..10_000u32 {
            let w = place_on(&salt(), nodes, &Needs::default(), b"t", &i.to_be_bytes(), 1)[0];
            wins[w as usize] += 1;
        }
        // Expected shares: 3/5, 1/5, 1/5.
        assert!((5600..6400).contains(&wins[1]), "{wins:?}");
        assert!((1600..2400).contains(&wins[2]), "{wins:?}");
    }

    #[test]
    fn needs_filter_nodes() {
        let gpu = profile(1, &["gpu"], 32_000, "home");
        let small = profile(1, &[], 1_000, "home");
        let off = profile(0, &["gpu"], 64_000, "home");
        let nodes = [(1, &gpu), (2, &small), (3, &off)];
        let needs = Needs {
            features: ["gpu".to_string()].into(),
            at_least: [("ram-mb".to_string(), 16_000)].into(),
        };
        for i in 0..100u32 {
            assert_eq!(
                place_on(&salt(), nodes, &needs, b"t", &i.to_be_bytes(), 3),
                vec![1]
            );
        }
    }

    #[test]
    fn same_cluster_first_keeps_order() {
        let cluster =
            |w: WorkerId| Some(if w.is_multiple_of(2) { "home" } else { "cloud" }.to_string());
        assert_eq!(
            prefer_cluster(vec![5, 2, 7, 4], "home", cluster),
            vec![2, 4, 5, 7]
        );
    }
}
