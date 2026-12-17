//! Select: deterministic choice of candidates for a key, at any scope.
//!
//! For a key `k`, weighted rendezvous hashing gives every candidate of the
//! root cluster one place in one global order `≺_k`: by `(W(m), S(m), m)`
//! descending, the weighted score, the score and the id of
//! `docs/protocol.md`, sections 6.3 and 6.5. A candidate set `C` keeps the
//! order among its own members, so the ranking
//!
//! ```text
//! rank_k(C) = ≺_k restricted to C
//! ```
//!
//! is natural in `C`: for `C ⊆ C'`, restricting `rank_k(C')` to `C` gives
//! `rank_k(C)`. A candidate's place never depends on who else is there. The
//! local order puts nearer candidates first, by `(u(p, m) ascending, ≺_k)`,
//! and is natural too.
//!
//! [`Ranking::select`] is that ranking at `C = G ∩ B(p, r)`, the candidates
//! inside a scope, cut by a [`Count`]:
//!
//! - **`N(n)`**: the first `n`. A candidate that wins against more
//!   competitors also wins against fewer: `top_n(C') ∩ C ⊆ top_n(C)`. So a
//!   join moves at most the newcomer in, and a leave of an unselected
//!   candidate moves nothing.
//! - **Exact share `p`**: the first `ceil(p · n)` of the `n` candidates in
//!   scope, raised to a minimum and lowered to a maximum. A join or a leave
//!   changes at most two selected candidates.
//! - **Sampled share `p`**: every candidate whose own score clears the
//!   threshold of `p`, which a candidate of weight `w` does with chance
//!   `1 − (1 − p)^w`. Each candidate decides alone, with no view
//!   ([`Ranking::sampled`]): the selection is one global subset of the
//!   root cluster, restricted to the scope.
//!
//! One mechanism serves every scope. A scope only restricts the candidates
//! to a ball of the [`Hierarchy`]; the ranking and the cut are the same at a
//! node, at a cluster and at the root cluster. A key's **home** at radius
//! `r` is chosen the same way, one level up: the blocks of the radius-`r`
//! partition are ranked by weighted rendezvous, each weighted by its
//! candidates' weights.
//!
//! Select is a pure function: it sends no message. Its answer is as agreed
//! as its inputs, so a [`Selection`] names the view epoch and the hierarchy
//! epoch it was computed at ([`AtEpochs`]).
//!
//! ```
//! use noxerve_placement::GroupSalt;
//! use noxerve_placement::hierarchy::{Cost, Hierarchy};
//! use noxerve_placement::select::{Candidate, Candidates, Count, Order, Radius, Ranking, Scope};
//!
//! let hierarchy = Hierarchy::from_paths(1, [
//!     (1, vec!["asia", "taipei", "rack-3"]),
//!     (2, vec!["asia", "taipei", "rack-3"]),
//!     (3, vec!["asia", "taipei", "rack-4"]),
//!     (4, vec!["asia", "tokyo", "rack-1"]),
//!     (5, vec!["europe", "paris", "rack-1"]),
//!     (6, vec!["europe", "paris", "rack-2"]),
//! ]);
//! // One worker per node, at view epoch 7; node 4 has twice the capacity.
//! let workers = Candidates::new(7, (1..=6).map(|n| Candidate {
//!     id: 100 + n,
//!     node: n,
//!     weight: if n == 4 { 2 } else { 1 },
//! }));
//! let salt = GroupSalt::derive(b"lab");
//! let ranking = Ranking::new(&salt, b"replicas", b"user:42");
//!
//! // Three replicas in the smallest cluster around node 1 that holds three.
//! let cover = Scope::Around { node: 1, radius: Radius::Cover(3) };
//! let near = ranking.select(&workers, &hierarchy, cover, Order::Global, Count::N(3));
//! assert_eq!(near.chosen.len(), 3);
//! assert_eq!(near.radius, Cost::Finite(2)); // Taipei: nodes 1, 2 and 3
//! assert_eq!((near.at.view, near.at.hierarchy), (7, 1));
//!
//! // A tenth of the whole group, each worker deciding alone.
//! let tenth = Count::Sampled { per_million: 100_000 };
//! let sampled = ranking.select(&workers, &hierarchy, Scope::Root, Order::Global, tenth);
//! for id in &sampled.chosen {
//!     let me = workers.members().iter().find(|c| c.id == *id).unwrap();
//!     assert!(ranking.sampled(me, 100_000));
//! }
//!
//! // Exactly a third, at least one, of the workers in Asia.
//! let asia = Scope::Around { node: 1, radius: Radius::Cost(Cost::Finite(3)) };
//! let third = Count::Exact { per_million: 333_334, min: 1, max: u32::MAX };
//! let chosen = ranking.select(&workers, &hierarchy, asia, Order::Global, third).chosen;
//! assert_eq!(chosen.len(), 2); // ceil(4 / 3) of the four in Asia
//! ```
//!
//! The laws are the property tests in `tests/select_laws.rs`, specified in
//! `docs/protocol.md`, section 6.12.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use crate::hierarchy::{Ball, Cost, Hierarchy, NodeId};
use crate::{GroupSalt, WorkerId, neg_log2_fixed, score_h, weighted_score};

/// One million: shares are counted in parts per million.
pub const PER_MILLION: u32 = 1_000_000;

/// A candidate for selection: a worker, the node it runs on, and its weight.
///
/// A candidate of weight 2 is chosen about twice as often as one of weight 1.
/// A candidate of weight 0 is never selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Candidate {
    /// The candidate's id: a worker id, or a node id when nodes are chosen.
    pub id: WorkerId,
    /// The node the candidate runs on.
    pub node: NodeId,
    /// Relative capacity.
    pub weight: u32,
}

/// A view of candidates `(G_e, e)`: the candidates, with their nodes and
/// weights, as of a view epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidates {
    epoch: u64,
    members: Vec<Candidate>,
}

impl Candidates {
    /// A view at `epoch`. The candidates are a set, sorted by id: an id
    /// given more than once keeps its entry with the largest weight, and
    /// among those the least node.
    pub fn new(epoch: u64, members: impl IntoIterator<Item = Candidate>) -> Self {
        let mut by_id: BTreeMap<WorkerId, Candidate> = BTreeMap::new();
        for c in members {
            by_id
                .entry(c.id)
                .and_modify(|held| {
                    if (c.weight, Reverse(c.node)) > (held.weight, Reverse(held.node)) {
                        *held = c;
                    }
                })
                .or_insert(c);
        }
        Self {
            epoch,
            members: by_id.into_values().collect(),
        }
    }

    /// The view epoch `e`.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The candidates, sorted by id.
    pub fn members(&self) -> &[Candidate] {
        &self.members
    }

    /// The candidates `keep` accepts, at the same epoch: a subobject.
    pub fn restrict(&self, keep: impl Fn(&Candidate) -> bool) -> Self {
        Self {
            epoch: self.epoch,
            members: self.members.iter().copied().filter(|c| keep(c)).collect(),
        }
    }
}

/// A radius: a cost in the hierarchy's units, or `cover(k)`, the least
/// radius whose ball around the centre holds `k` eligible candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radius {
    /// A fixed radius.
    Cost(Cost),
    /// `cover(k)`: the smallest cluster around the centre that holds at
    /// least `k` candidates of positive weight; the root when there are
    /// fewer.
    Cover(u32),
}

/// The part of the root cluster a selection acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Radius `∞`: the root cluster, so every candidate.
    Root,
    /// `B(node, radius)`: the cluster of radius `radius` around `node`,
    /// usually the caller's own (anchor `own`). Radius 0 is the node.
    Around {
        /// The centre.
        node: NodeId,
        /// The radius.
        radius: Radius,
    },
    /// The key's home cluster at radius `radius` (anchor `key`): the block
    /// of the radius-`radius` partition that the key ranks first
    /// ([`Ranking::home`]).
    Home {
        /// The radius.
        radius: Cost,
    },
}

/// The order a ranking follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The key's global order `≺_k`.
    Global,
    /// Nearer `node` first, by `u(node, ·)`, and by `≺_k` among candidates
    /// at the same distance.
    Local(NodeId),
}

/// How many of the ranked candidates a selection takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// The first `n`, or every candidate when there are fewer.
    N(u32),
    /// The first `ceil(per_million · n / 10^6)` of the `n` candidates in
    /// scope, raised to `min`, then lowered to `max` and to `n`.
    Exact {
        /// The share, in parts per million; above one million counts as one
        /// million.
        per_million: u32,
        /// The least number selected, when the scope holds that many.
        min: u32,
        /// The largest number selected.
        max: u32,
    },
    /// Each candidate whose score clears the threshold of the share: a
    /// candidate of weight `w` with chance `1 − (1 − p)^w`.
    Sampled {
        /// The share `p`, in parts per million; 0 selects no candidate, one
        /// million or more selects every candidate of positive weight.
        per_million: u32,
    },
}

/// The number an exact share takes out of `n` candidates:
/// `ceil(per_million · n / 10^6)`, raised to `min`, then lowered to `max`
/// and to `n`.
pub fn exact_size(per_million: u32, min: u32, max: u32, n: usize) -> usize {
    let p = u128::from(per_million.min(PER_MILLION));
    let share = (p * n as u128).div_ceil(u128::from(PER_MILLION));
    let size = share.max(u128::from(min)).min(u128::from(max));
    usize::try_from(size).unwrap_or(usize::MAX).min(n)
}

/// The epochs a selection was computed at: it is agreed by every process
/// that computes it at the same two epochs, and a receiver that knows newer
/// ones refuses what was decided on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AtEpochs {
    /// The view epoch `e` of the candidates.
    pub view: u64,
    /// The hierarchy epoch `η`.
    pub hierarchy: u64,
}

/// The result of a selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// The selected candidates' ids, in ranking order.
    pub chosen: Vec<WorkerId>,
    /// The radius the scope came to: a fixed radius as given, `cover(k)` as
    /// the cost it resolved to, and `∞` for the root.
    pub radius: Cost,
    /// The epochs of the inputs.
    pub at: AtEpochs,
}

/// The ranking `rank_{σ,δ,k}` of one key: a salt, a domain and a key.
#[derive(Clone, Copy, Debug)]
pub struct Ranking<'a> {
    salt: &'a GroupSalt,
    domain: &'a [u8],
    key: &'a [u8],
}

/// The domain suffix under which the blocks of a partition are ranked for a
/// key's home.
const HOME: &[u8] = b"/home";

/// The sort key of `≺_k`, in ascending order: larger `(W, S, id)` first.
type GlobalKey = Reverse<(u128, [u8; 32], WorkerId)>;

impl<'a> Ranking<'a> {
    /// The ranking for `key` under `domain`, in the group of `salt`.
    pub fn new(salt: &'a GroupSalt, domain: &'a [u8], key: &'a [u8]) -> Self {
        Self { salt, domain, key }
    }

    fn global_key(&self, c: &Candidate) -> GlobalKey {
        let s = self.salt.score(self.domain, self.key, c.id);
        Reverse((weighted_score(&s, u64::from(c.weight)), s, c.id))
    }

    /// `rank_k(C)`: the candidates of positive weight, best first, in the
    /// global or the local order.
    pub fn rank(
        &self,
        candidates: &Candidates,
        order: Order,
        hierarchy: &Hierarchy,
    ) -> Vec<WorkerId> {
        self.ranked(candidates.members.iter(), order, hierarchy)
    }

    fn ranked<'c>(
        &self,
        candidates: impl Iterator<Item = &'c Candidate>,
        order: Order,
        hierarchy: &Hierarchy,
    ) -> Vec<WorkerId> {
        let eligible = candidates.filter(|c| c.weight > 0);
        match order {
            Order::Global => {
                let mut keyed: Vec<GlobalKey> = eligible.map(|c| self.global_key(c)).collect();
                keyed.sort_unstable();
                keyed.into_iter().map(|Reverse((_, _, id))| id).collect()
            }
            Order::Local(from) => {
                let around = hierarchy.around(from);
                let mut keyed: Vec<(Cost, GlobalKey)> = eligible
                    .map(|c| (around.distance(c.node), self.global_key(c)))
                    .collect();
                keyed.sort_unstable();
                keyed
                    .into_iter()
                    .map(|(_, Reverse((_, _, id)))| id)
                    .collect()
            }
        }
    }

    /// Whether `candidate` is in the sampled share `per_million` for this
    /// key. It depends only on the salt, the domain, the key, the candidate's
    /// id and weight and the share, so every process, the candidate
    /// included, decides it alone and alike, with no view.
    pub fn sampled(&self, candidate: &Candidate, per_million: u32) -> bool {
        if candidate.weight == 0 || per_million == 0 {
            return false;
        }
        if per_million >= PER_MILLION {
            return true;
        }
        let s = self.salt.score(self.domain, self.key, candidate.id);
        let h = score_h(&s);
        // h_p = floor((10^6 − p) · 2^64 / 10^6), in 1..2^64 since p < 10^6.
        let h_p = ((u128::from(PER_MILLION - per_million) << 64) / u128::from(PER_MILLION)) as u64;
        // Selected iff -log2(h) <= w · -log2(h_p): h is at least
        // (1 − p)^w of the range, which has chance 1 − (1 − p)^w.
        u128::from(neg_log2_fixed(h))
            <= u128::from(candidate.weight) * u128::from(neg_log2_fixed(h_p))
    }

    /// `home(k, r)`: the block of the radius-`radius` partition that this
    /// key ranks first, among the blocks that hold a candidate of positive
    /// weight. Each block is named by its least node id, weighted by the sum
    /// of its candidates' weights, and ranked by weighted rendezvous under
    /// the domain followed by `/home`. At radius `∞` the home is the root
    /// cluster. `None` when no candidate has positive weight.
    pub fn home<'h>(
        &self,
        radius: Cost,
        candidates: &Candidates,
        hierarchy: &'h Hierarchy,
    ) -> Option<Ball<'h>> {
        let mut blocks: BTreeMap<NodeId, (u64, Ball<'h>)> = BTreeMap::new();
        for c in candidates.members.iter().filter(|c| c.weight > 0) {
            let ball = hierarchy.ball(c.node, radius);
            // The root is the only block at radius ∞, so its name does not
            // matter.
            let name = ball.least().unwrap_or(0);
            blocks.entry(name).or_insert((0, ball)).0 += u64::from(c.weight);
        }
        let domain: Vec<u8> = [self.domain, HOME].concat();
        blocks
            .into_iter()
            .map(|(name, (weight, ball))| {
                let s = self.salt.score(&domain, self.key, name);
                ((weighted_score(&s, weight), s, name), ball)
            })
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, ball)| ball)
    }

    /// `select(k, scope, count)`: the ranking of the candidates inside the
    /// scope, in `order`, cut by `count`. A candidate of weight 0 is never
    /// selected, and `cover(k)` and exact shares count only candidates of
    /// positive weight.
    pub fn select(
        &self,
        candidates: &Candidates,
        hierarchy: &Hierarchy,
        scope: Scope,
        order: Order,
        count: Count,
    ) -> Selection {
        let at = AtEpochs {
            view: candidates.epoch,
            hierarchy: hierarchy.epoch(),
        };
        let eligible = || candidates.members.iter().filter(|c| c.weight > 0);
        let (ball, radius) = match scope {
            Scope::Root => (None, Cost::Infinite),
            Scope::Around { node, radius } => {
                let radius = match radius {
                    Radius::Cost(r) => r,
                    Radius::Cover(k) => {
                        hierarchy.cover(node, k as usize, eligible().map(|c| c.node))
                    }
                };
                (Some(hierarchy.ball(node, radius)), radius)
            }
            Scope::Home { radius } => match self.home(radius, candidates, hierarchy) {
                Some(ball) => (Some(ball), radius),
                None => {
                    return Selection {
                        chosen: Vec::new(),
                        radius,
                        at,
                    };
                }
            },
        };
        let in_scope = || eligible().filter(|c| ball.is_none_or(|b| b.contains(c.node)));
        let chosen = match count {
            Count::Sampled { per_million } => self.ranked(
                in_scope().filter(|c| self.sampled(c, per_million)),
                order,
                hierarchy,
            ),
            Count::N(n) => {
                let mut ranked = self.ranked(in_scope(), order, hierarchy);
                ranked.truncate(n as usize);
                ranked
            }
            Count::Exact {
                per_million,
                min,
                max,
            } => {
                let mut ranked = self.ranked(in_scope(), order, hierarchy);
                ranked.truncate(exact_size(per_million, min, max, ranked.len()));
                ranked
            }
        };
        Selection { chosen, radius, at }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{View, place};

    fn salt() -> &'static GroupSalt {
        static SALT: std::sync::LazyLock<GroupSalt> =
            std::sync::LazyLock::new(|| GroupSalt::derive(b"select"));
        &SALT
    }

    fn workers(n: u64) -> Candidates {
        Candidates::new(
            1,
            (1..=n).map(|id| Candidate {
                id,
                node: id,
                weight: 1,
            }),
        )
    }

    fn flat(n: u64) -> Hierarchy {
        Hierarchy::from_paths(7, (1..=n).map(|id| (id, Vec::<String>::new())))
    }

    #[test]
    fn equal_weights_rank_as_place() {
        let view = View::new(1, 1..=20);
        for i in 0..200u32 {
            let key = i.to_be_bytes();
            let ranking = Ranking::new(salt(), b"task", &key);
            assert_eq!(
                ranking.rank(&workers(20), Order::Global, &flat(20)),
                place(salt(), &view, b"task", &key, 20)
            );
        }
    }

    #[test]
    fn counts_cut_the_ranking() {
        let ranking = Ranking::new(salt(), b"task", b"k");
        let full = ranking.rank(&workers(10), Order::Global, &flat(10));
        let take = |count| {
            ranking
                .select(&workers(10), &flat(10), Scope::Root, Order::Global, count)
                .chosen
        };
        assert_eq!(take(Count::N(3)), full[..3]);
        assert_eq!(take(Count::N(30)), full);
        let exact = |per_million, min, max| Count::Exact {
            per_million,
            min,
            max,
        };
        assert_eq!(take(exact(250_000, 0, u32::MAX)), full[..3]);
        assert_eq!(take(exact(250_000, 5, u32::MAX)), full[..5]);
        assert_eq!(take(exact(250_000, 0, 2)), full[..2]);
        assert!(take(Count::Sampled { per_million: 0 }).is_empty());
        assert_eq!(
            take(Count::Sampled {
                per_million: PER_MILLION
            }),
            full
        );
    }

    #[test]
    fn exact_sizes() {
        assert_eq!(exact_size(500_000, 0, u32::MAX, 5), 3);
        assert_eq!(exact_size(1, 0, u32::MAX, 5), 1);
        assert_eq!(exact_size(0, 0, u32::MAX, 5), 0);
        assert_eq!(exact_size(0, 2, u32::MAX, 5), 2);
        assert_eq!(exact_size(0, 9, u32::MAX, 5), 5);
        assert_eq!(exact_size(2_000_000, 0, 3, 5), 3);
        assert_eq!(exact_size(500_000, 4, 2, 9), 2);
    }

    #[test]
    fn selection_names_its_epochs() {
        let ranking = Ranking::new(salt(), b"task", b"k");
        let s = ranking.select(
            &workers(3),
            &flat(3),
            Scope::Root,
            Order::Global,
            Count::N(1),
        );
        assert_eq!(
            s.at,
            AtEpochs {
                view: 1,
                hierarchy: 7
            }
        );
        assert_eq!(s.radius, Cost::Infinite);
    }

    #[test]
    fn weight_zero_is_never_selected() {
        let candidates = Candidates::new(
            1,
            [
                Candidate {
                    id: 1,
                    node: 1,
                    weight: 0,
                },
                Candidate {
                    id: 2,
                    node: 2,
                    weight: 1,
                },
            ],
        );
        let ranking = Ranking::new(salt(), b"task", b"k");
        for count in [
            Count::N(2),
            Count::Sampled {
                per_million: PER_MILLION,
            },
        ] {
            let s = ranking.select(&candidates, &flat(2), Scope::Root, Order::Global, count);
            assert_eq!(s.chosen, vec![2]);
        }
    }
}
