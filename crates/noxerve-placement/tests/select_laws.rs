//! Law tests for select (`docs/foundations.md`, R5, and
//! `docs/protocol.md`, section 6.12): one test per law, named after the law,
//! with the law stated in its doc comment.
//!
//! The structural laws are property tests over random candidates, weights,
//! hierarchies, scopes and counts. The statistical laws (weights, the
//! sampled rate and independence, the moved fraction) run over many keys
//! with a fixed salt, so they give the same result on every run; each bound
//! is five standard deviations of the binomial count it checks.
//!
//! Identifiers come from small ranges, so repeated ids, candidates sharing a
//! node, weight 0 and nodes the hierarchy does not list are all frequent.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use noxerve_placement::hierarchy::{Cost, Hierarchy, NodeId};
use noxerve_placement::select::{
    Candidate, Candidates, Count, Order, PER_MILLION, Radius, Ranking, Scope, Selection, exact_size,
};
use noxerve_placement::{GroupSalt, WorkerId};
use proptest::prelude::*;

const CASES: u32 = 256;

static SALT: LazyLock<GroupSalt> = LazyLock::new(|| GroupSalt::derive(b"select law tests"));

fn ranking(key: &[u8]) -> Ranking<'_> {
    Ranking::new(&SALT, b"law", key)
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// Nodes 0 to 7 are listed in hierarchies; 8 and 9 are not.
const NODES: u64 = 10;

fn candidate() -> impl Strategy<Value = Candidate> {
    (
        0u64..30,
        0u64..NODES,
        prop_oneof![1 => Just(0u32), 6 => 1u32..4],
    )
        .prop_map(|(id, node, weight)| Candidate { id, node, weight })
}

fn candidates() -> impl Strategy<Value = Candidates> {
    (any::<u64>(), prop::collection::vec(candidate(), 0..16))
        .prop_map(|(epoch, members)| Candidates::new(epoch, members))
}

/// A hierarchy over nodes 0 to 7: from location paths, or from a table of
/// costs with missing pairs.
fn hierarchy() -> impl Strategy<Value = Hierarchy> {
    let paths = prop::collection::vec(
        prop::collection::vec(prop::sample::select(vec!["a", "b"]), 0..3),
        8,
    )
    .prop_map(|paths| Hierarchy::from_paths(3, (0u64..).zip(paths)));
    let costs = prop::collection::vec((0u64..8, 0u64..8, 0u32..6), 0..20).prop_map(|t| {
        Hierarchy::from_costs(
            3,
            0..8,
            t.into_iter().map(|(a, b, c)| (a, b, Cost::Finite(c))),
        )
    });
    prop_oneof![paths, costs]
}

fn key() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..4)
}

fn radius_cost() -> impl Strategy<Value = Cost> {
    prop_oneof![5 => (0u32..5).prop_map(Cost::Finite), 1 => Just(Cost::Infinite)]
}

/// A scope at a fixed radius: the root, or a ball around a node.
fn fixed_scope() -> impl Strategy<Value = Scope> {
    prop_oneof![
        1 => Just(Scope::Root),
        4 => (0u64..NODES, radius_cost()).prop_map(|(node, r)| Scope::Around {
            node,
            radius: Radius::Cost(r),
        }),
    ]
}

/// Any scope, including `cover(k)` and a key's home.
fn scope() -> impl Strategy<Value = Scope> {
    prop_oneof![
        3 => fixed_scope(),
        1 => (0u64..NODES, 0u32..6).prop_map(|(node, k)| Scope::Around {
            node,
            radius: Radius::Cover(k),
        }),
        1 => radius_cost().prop_map(|radius| Scope::Home { radius }),
    ]
}

fn order() -> impl Strategy<Value = Order> {
    prop_oneof![Just(Order::Global), (0u64..NODES).prop_map(Order::Local)]
}

fn share() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(0),
        1 => Just(PER_MILLION),
        6 => 0u32..=PER_MILLION,
    ]
}

/// A count whose selection is natural in the candidates: `N(n)` or a
/// sampled share.
fn natural_count() -> impl Strategy<Value = Count> {
    prop_oneof![
        (0u32..8).prop_map(Count::N),
        share().prop_map(|per_million| Count::Sampled { per_million }),
    ]
}

fn exact() -> impl Strategy<Value = Count> {
    (share(), 0u32..4, prop_oneof![Just(u32::MAX), 0u32..10]).prop_map(|(per_million, min, max)| {
        Count::Exact {
            per_million,
            min,
            max,
        }
    })
}

fn count() -> impl Strategy<Value = Count> {
    prop_oneof![natural_count(), exact()]
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn select(
    key: &[u8],
    c: &Candidates,
    h: &Hierarchy,
    scope: Scope,
    order: Order,
    count: Count,
) -> Selection {
    ranking(key).select(c, h, scope, order, count)
}

fn set(ids: &[WorkerId]) -> BTreeSet<WorkerId> {
    ids.iter().copied().collect()
}

/// The ids of `c`, in the order of `ranked`, that `c` holds.
fn restricted(ranked: &[WorkerId], c: &Candidates) -> Vec<WorkerId> {
    let ids: BTreeSet<_> = c.members().iter().map(|m| m.id).collect();
    ranked
        .iter()
        .copied()
        .filter(|id| ids.contains(id))
        .collect()
}

/// A subset of `c`, chosen by the bits of `mask`.
fn subset(c: &Candidates, mask: u32) -> Candidates {
    c.restrict(|m| mask & (1 << (m.id % 32)) != 0)
}

/// The candidates of positive weight whose node is in the ball of a fixed
/// scope.
fn in_fixed_scope(c: &Candidates, h: &Hierarchy, scope: Scope) -> Vec<Candidate> {
    c.members()
        .iter()
        .copied()
        .filter(|m| m.weight > 0)
        .filter(|m| match scope {
            Scope::Root => true,
            Scope::Around {
                node,
                radius: Radius::Cost(r),
            } => h.ball(node, r).contains(m.node),
            _ => unreachable!("a fixed scope"),
        })
        .collect()
}

fn newcomer() -> impl Strategy<Value = Candidate> {
    (30u64..40, 0u64..NODES, 1u32..4).prop_map(|(id, node, weight)| Candidate { id, node, weight })
}

fn with(c: &Candidates, m: Candidate) -> Candidates {
    Candidates::new(c.epoch(), c.members().iter().copied().chain([m]))
}

// ---------------------------------------------------------------------------
// Structural laws
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// SE2 and SE11, deterministic and agreed: the same inputs give the same
    /// selection, whatever order the candidates are listed in and however
    /// often each is repeated, and the selection names the view epoch and
    /// the hierarchy epoch it was computed at.
    #[test]
    fn select_is_deterministic_and_order_independent(
        c in candidates(), h in hierarchy(), key in key(),
        scope in scope(), order in order(), count in count(),
    ) {
        let first = select(&key, &c, &h, scope, order, count);
        prop_assert_eq!(&first, &select(&key, &c, &h, scope, order, count));
        let mut listed: Vec<Candidate> = c.members().to_vec();
        listed.reverse();
        listed.extend(c.members().iter().map(|m| Candidate { weight: 0, ..*m }));
        listed.extend(c.members().iter().copied());
        let again = Candidates::new(c.epoch(), listed);
        prop_assert_eq!(&first, &select(&key, &again, &h, scope, order, count));
        prop_assert_eq!(first.at.view, c.epoch());
        prop_assert_eq!(first.at.hierarchy, h.epoch());
    }

    /// SE1, naturality: for `C ⊆ C'`, the ranking of `C'` restricted to `C`
    /// is the ranking of `C`, in the global and in the local order.
    #[test]
    fn ranking_is_natural(
        c in candidates(), mask in any::<u32>(), h in hierarchy(), key in key(), order in order(),
    ) {
        let small = subset(&c, mask);
        let r = ranking(&key);
        prop_assert_eq!(
            restricted(&r.rank(&c, order, &h), &small),
            r.rank(&small, order, &h)
        );
    }

    /// SE3, distinct and in scope: a selection names distinct candidates of
    /// positive weight whose nodes lie in the scope, and `N(n)` takes
    /// `min(n, number in scope)` of them.
    #[test]
    fn select_returns_distinct_candidates_in_scope(
        c in candidates(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), count in count(),
    ) {
        let got = select(&key, &c, &h, scope, order, count).chosen;
        prop_assert_eq!(set(&got).len(), got.len());
        let inside: BTreeSet<WorkerId> =
            in_fixed_scope(&c, &h, scope).iter().map(|m| m.id).collect();
        prop_assert!(set(&got).is_subset(&inside));
        if let Count::N(n) = count {
            prop_assert_eq!(got.len(), (n as usize).min(inside.len()));
        }
    }

    /// SE5, lax naturality of `N`: for `C ⊆ C'`, `top_n(C') ∩ C ⊆ top_n(C)`:
    /// a candidate that wins against more competitors wins against fewer.
    #[test]
    fn n_is_lax_natural(
        c in candidates(), mask in any::<u32>(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), n in 0u32..8,
    ) {
        let small = subset(&c, mask);
        let big_top = select(&key, &c, &h, scope, order, Count::N(n)).chosen;
        let small_top = set(&select(&key, &small, &h, scope, order, Count::N(n)).chosen);
        prop_assert!(set(&restricted(&big_top, &small)).is_subset(&small_top));
    }

    /// Naturality, at a fixed scope: removing a candidate that `N(n)` or a
    /// sampled share did not select changes nothing.
    #[test]
    fn removing_an_unselected_candidate_changes_nothing(
        c in candidates(), pick in any::<prop::sample::Index>(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), count in natural_count(),
    ) {
        prop_assume!(!c.members().is_empty());
        let gone = pick.get(c.members()).id;
        let before = select(&key, &c, &h, scope, order, count).chosen;
        prop_assume!(!before.contains(&gone));
        let after = select(&key, &c.restrict(|m| m.id != gone), &h, scope, order, count).chosen;
        prop_assert_eq!(after, before);
    }

    /// SE5, minimal disruption, at a fixed scope: a newcomer moves at most
    /// itself in: `top_n(C ∪ {m}) ⊆ top_n(C) ∪ {m}`, and a sampled share
    /// gains the newcomer or nothing.
    #[test]
    fn adding_a_candidate_moves_at_most_itself(
        c in candidates(), m in newcomer(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), count in natural_count(),
    ) {
        let before = set(&select(&key, &c, &h, scope, order, count).chosen);
        let after = set(&select(&key, &with(&c, m), &h, scope, order, count).chosen);
        let mut allowed = before.clone();
        allowed.insert(m.id);
        prop_assert!(after.is_subset(&allowed));
        if let Count::Sampled { .. } = count {
            let mut without = after.clone();
            without.remove(&m.id);
            prop_assert_eq!(without, before);
        }
    }

    /// SE6, exact share size: an exact share takes `ceil(p · n)` of the `n`
    /// candidates in scope, raised to `min`, then lowered to `max` and to
    /// `n`, and they are the first of the ranking.
    #[test]
    fn exact_share_has_its_size(
        c in candidates(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), count in exact(),
    ) {
        let Count::Exact { per_million, min, max } = count else { unreachable!() };
        let n = in_fixed_scope(&c, &h, scope).len();
        let got = select(&key, &c, &h, scope, order, count).chosen;
        let ceiling = (u64::from(per_million) * n as u64).div_ceil(u64::from(PER_MILLION));
        let expected = (ceiling.max(u64::from(min)).min(u64::from(max)) as usize).min(n);
        prop_assert_eq!(got.len(), expected);
        prop_assert_eq!(got.len(), exact_size(per_million, min, max, n));
        if min == 0 && max == u32::MAX {
            prop_assert_eq!(got.len() as u64, ceiling);
        }
        let all = select(&key, &c, &h, scope, order, Count::N(u32::MAX)).chosen;
        prop_assert_eq!(&got[..], &all[..got.len()]);
    }

    /// SE8, exact share disruption: a join or a leave changes at most two
    /// selected candidates (one in, one out).
    #[test]
    fn exact_share_moves_at_most_two(
        c in candidates(), m in newcomer(), h in hierarchy(), key in key(),
        scope in fixed_scope(), order in order(), count in exact(),
    ) {
        let before = set(&select(&key, &c, &h, scope, order, count).chosen);
        let after = set(&select(&key, &with(&c, m), &h, scope, order, count).chosen);
        prop_assert!(before.symmetric_difference(&after).count() <= 2);
    }

    /// SE7, monotone in the share: `p ≤ p' ⟹ select(p) ⊆ select(p')`, for
    /// exact and sampled shares alike.
    #[test]
    fn shares_are_monotone_in_the_share(
        c in candidates(), h in hierarchy(), key in key(), scope in scope(), order in order(),
        p in share(), q in share(), min in 0u32..4, max in prop_oneof![Just(u32::MAX), 0u32..10],
    ) {
        let (low, high) = (p.min(q), p.max(q));
        let pick = |count| set(&select(&key, &c, &h, scope, order, count).chosen);
        let sampled = |per_million| pick(Count::Sampled { per_million });
        let exact = |per_million| pick(Count::Exact { per_million, min, max });
        prop_assert!(sampled(low).is_subset(&sampled(high)));
        prop_assert!(exact(low).is_subset(&exact(high)));
    }

    /// SE9, sampled naturality and independence: a candidate is in a sampled
    /// share exactly when it decides so alone, from the salt, the key, its
    /// id, its weight and the share; so `S(C) = S(C') ∩ C`.
    #[test]
    fn sampled_share_is_natural_and_decided_alone(
        c in candidates(), mask in any::<u32>(), h in hierarchy(), key in key(),
        scope in fixed_scope(), p in share(),
    ) {
        let count = Count::Sampled { per_million: p };
        let got = set(&select(&key, &c, &h, scope, Order::Global, count).chosen);
        let alone: BTreeSet<WorkerId> = in_fixed_scope(&c, &h, scope)
            .iter()
            .filter(|m| ranking(&key).sampled(m, p))
            .map(|m| m.id)
            .collect();
        prop_assert_eq!(&got, &alone);
        let small = subset(&c, mask);
        let small_got = set(&select(&key, &small, &h, scope, Order::Global, count).chosen);
        let ids: BTreeSet<_> = small.members().iter().map(|m| m.id).collect();
        prop_assert_eq!(small_got, got.intersection(&ids).copied().collect::<BTreeSet<_>>());
    }

    /// SC2, monotone in the radius: `r ≤ r'` gives nested scopes; a sampled
    /// share at `r` is the one at `r'` restricted, and `N(n)` at `r'`
    /// restricted to `B(p, r)` lies in `N(n)` at `r`.
    #[test]
    fn scopes_are_monotone_in_the_radius(
        c in candidates(), h in hierarchy(), key in key(), node in 0u64..NODES,
        r in radius_cost(), s in radius_cost(), order in order(), n in 0u32..8, p in share(),
    ) {
        let (near, far) = (r.min(s), r.max(s));
        let at = |r| Scope::Around { node, radius: Radius::Cost(r) };
        let ids = |v: Vec<Candidate>| v.iter().map(|m| m.id).collect::<BTreeSet<_>>();
        let (inner, outer) = (ids(in_fixed_scope(&c, &h, at(near))), ids(in_fixed_scope(&c, &h, at(far))));
        prop_assert!(inner.is_subset(&outer));
        let sampled = |r| set(&select(&key, &c, &h, at(r), order, Count::Sampled { per_million: p }).chosen);
        prop_assert_eq!(
            sampled(near),
            sampled(far).intersection(&inner).copied().collect::<BTreeSet<_>>()
        );
        let top = |r| set(&select(&key, &c, &h, at(r), order, Count::N(n)).chosen);
        prop_assert!(top(far).intersection(&inner).copied().collect::<BTreeSet<_>>().is_subset(&top(near)));
    }

    /// One mechanism at every scope: selecting at a scope is selecting at
    /// the root among the candidates inside it. The ranking and the cut do
    /// not depend on the scope; a key's home works the same way.
    #[test]
    fn a_scope_restricts_the_candidates_and_nothing_else(
        c in candidates(), h in hierarchy(), key in key(),
        scope in scope(), order in order(), count in count(),
    ) {
        let got = select(&key, &c, &h, scope, order, count);
        let ball = match scope {
            Scope::Root => None,
            // `cover(k)` resolves to a radius, which the selection names.
            Scope::Around { node, .. } => Some(h.ball(node, got.radius)),
            Scope::Home { radius } => ranking(&key).home(radius, &c, &h),
        };
        let inside = c.restrict(|m| ball.is_none_or(|b| b.contains(m.node)));
        if matches!(scope, Scope::Home { .. }) && ball.is_none() {
            prop_assert!(got.chosen.is_empty());
        } else {
            let at_root = select(&key, &inside, &h, Scope::Root, order, count);
            prop_assert_eq!(got.chosen, at_root.chosen);
        }
    }

    /// SC3, centre independence: two nodes of one cluster select alike at
    /// its radius.
    #[test]
    fn members_of_a_cluster_select_alike(
        c in candidates(), h in hierarchy(), key in key(), p in 0u64..NODES, q in 0u64..NODES,
        r in radius_cost(), count in count(),
    ) {
        prop_assume!(h.ball(p, r).contains(q));
        let at = |node| Scope::Around { node, radius: Radius::Cost(r) };
        prop_assert_eq!(
            select(&key, &c, &h, at(p), Order::Global, count),
            select(&key, &c, &h, at(q), Order::Global, count)
        );
    }

    /// SE12, locality first: in the local order from `p`, `u(p, a) < u(p, b)`
    /// puts `a` before `b`.
    #[test]
    fn local_order_puts_nearer_candidates_first(
        c in candidates(), h in hierarchy(), key in key(), p in 0u64..NODES,
    ) {
        let ranked = ranking(&key).rank(&c, Order::Local(p), &h);
        let node_of = |id: WorkerId| c.members().iter().find(|m| m.id == id).unwrap().node;
        for pair in ranked.windows(2) {
            prop_assert!(h.distance(p, node_of(pair[0])) <= h.distance(p, node_of(pair[1])));
        }
    }

    /// `cover(k)`, as a scope: the smallest cluster around the centre that
    /// holds `k` candidates of positive weight, so `N(k)` there takes `k`
    /// whenever `k` exist.
    #[test]
    fn cover_scope_holds_k_candidates(
        c in candidates(), h in hierarchy(), key in key(), node in 0u64..NODES, k in 0u32..8,
    ) {
        let scope = Scope::Around { node, radius: Radius::Cover(k) };
        let got = select(&key, &c, &h, scope, Order::Global, Count::N(k));
        let eligible = c.members().iter().filter(|m| m.weight > 0).count();
        prop_assert_eq!(got.chosen.len(), (k as usize).min(eligible));
        if let Cost::Finite(f) = got.radius && f > 0 {
            let smaller = Scope::Around { node, radius: Radius::Cost(Cost::Finite(f - 1)) };
            prop_assert!(in_fixed_scope(&c, &h, smaller).len() < k as usize);
        }
    }

    /// SC4, home stability: a key's home at radius `r` is a block of the
    /// radius-`r` partition that holds a candidate, and a change of the
    /// hierarchy moves the home only when the old home is no longer a block
    /// or the new home was not one before.
    #[test]
    fn home_moves_only_with_the_clusters_it_creates_or_removes(
        c in candidates(), key in key(), r in radius_cost(),
        old in prop::collection::vec(prop::collection::vec(prop::sample::select(vec!["a", "b"]), 0..3), 8),
        changes in prop::collection::vec((0usize..8, prop::collection::vec(prop::sample::select(vec!["a", "b"]), 0..3)), 0..3),
    ) {
        let mut new = old.clone();
        for (i, path) in changes {
            new[i] = path;
        }
        let (h0, h1) = (
            Hierarchy::from_paths(1, (0u64..).zip(old)),
            Hierarchy::from_paths(2, (0u64..).zip(new)),
        );
        let all: Vec<NodeId> = (0..NODES).collect();
        let blocks = |h: &Hierarchy| -> BTreeSet<BTreeSet<NodeId>> {
            all.iter()
                .map(|&p| { let b = h.ball(p, r); all.iter().copied().filter(|&q| b.contains(q)).collect() })
                .collect()
        };
        let members = |b: noxerve_placement::hierarchy::Ball<'_>| -> BTreeSet<NodeId> {
            all.iter().copied().filter(|&q| b.contains(q)).collect()
        };
        let (Some(home0), Some(home1)) = (ranking(&key).home(r, &c, &h0), ranking(&key).home(r, &c, &h1)) else {
            prop_assert!(c.members().iter().all(|m| m.weight == 0));
            return Ok(());
        };
        let (m0, m1) = (members(home0), members(home1));
        prop_assert!(blocks(&h0).contains(&m0));
        prop_assert!(c.members().iter().any(|m| m.weight > 0 && home0.contains(m.node)));
        let (b0, b1) = (blocks(&h0), blocks(&h1));
        if b1.contains(&m0) && b0.contains(&m1) {
            prop_assert_eq!(m0, m1);
        }
    }
}

// ---------------------------------------------------------------------------
// Statistical laws
// ---------------------------------------------------------------------------

/// Checks that `count` out of `trials` is within five standard deviations
/// of the binomial mean for chance `q`.
fn assert_binomial(what: &str, count: usize, trials: usize, q: f64) {
    let mean = trials as f64 * q;
    let sd = (trials as f64 * q * (1.0 - q)).sqrt();
    assert!(
        (count as f64 - mean).abs() <= 5.0 * sd + 1.0,
        "{what}: {count} of {trials}, expected {mean:.1} ± {:.1}",
        5.0 * sd
    );
}

fn flat(nodes: u64) -> Hierarchy {
    Hierarchy::from_paths(1, (0..nodes).map(|n| (n, Vec::<String>::new())))
}

fn keys(n: u32) -> impl Iterator<Item = [u8; 4]> {
    (0..n).map(u32::to_be_bytes)
}

/// SE4, weights: over many keys, each candidate's share of first places is
/// its weight over the total weight.
#[test]
fn weights_are_respected_in_proportion() {
    let weights = [1u32, 2, 3, 4, 0, 6];
    let c = Candidates::new(
        1,
        weights.iter().zip(0u64..).map(|(&weight, id)| Candidate {
            id,
            node: id,
            weight,
        }),
    );
    let h = flat(6);
    let trials = 40_000;
    let mut wins = [0usize; 6];
    for key in keys(trials) {
        let first = select(&key, &c, &h, Scope::Root, Order::Global, Count::N(1)).chosen[0];
        wins[first as usize] += 1;
    }
    let total: u32 = weights.iter().sum();
    for (i, &w) in weights.iter().enumerate() {
        assert_binomial(
            &format!("weight {w}"),
            wins[i],
            trials as usize,
            f64::from(w) / f64::from(total),
        );
    }
}

/// SE10, sampled rate and independence: a candidate of weight `w` is in a
/// sampled share `p` with chance `1 − (1 − p)^w`, and two candidates are in
/// it together with the product of their chances.
#[test]
fn sampled_share_matches_its_rate_and_is_independent() {
    let candidates: Vec<Candidate> = (0..50u64)
        .map(|id| Candidate {
            id,
            node: id,
            weight: 1 + (id % 3) as u32,
        })
        .collect();
    for per_million in [10_000u32, 100_000, 500_000, 900_000] {
        let p = f64::from(per_million) / f64::from(PER_MILLION);
        let chance = |w: u32| 1.0 - (1.0 - p).powi(w as i32);
        let mut hits = [0usize; 4];
        let mut trials = [0usize; 4];
        // Pairs of neighbours in id order, whose weights differ.
        let (mut together, mut mean, mut variance) = (0usize, 0.0f64, 0.0f64);
        for key in keys(2_000) {
            let r = ranking(&key);
            let inside: Vec<bool> = candidates
                .iter()
                .map(|m| r.sampled(m, per_million))
                .collect();
            for (m, &is) in candidates.iter().zip(&inside) {
                trials[m.weight as usize] += 1;
                hits[m.weight as usize] += usize::from(is);
            }
            for i in 0..candidates.len() - 1 {
                together += usize::from(inside[i] && inside[i + 1]);
                let q = chance(candidates[i].weight) * chance(candidates[i + 1].weight);
                mean += q;
                variance += q * (1.0 - q);
            }
        }
        for w in 1..=3 {
            assert_binomial(
                &format!("p = {p}, weight {w}"),
                hits[w],
                trials[w],
                chance(w as u32),
            );
        }
        assert!(
            (together as f64 - mean).abs() <= 5.0 * variance.sqrt() + 1.0,
            "p = {p}: {together} pairs together, expected {mean:.1}"
        );
    }
}

/// Minimal disruption, counted: when a candidate of weight `w` joins
/// candidates of total weight `W`, the share of keys whose `N(1)` changes is
/// `w / (W + w)`; with equal weights, `N(n)` changes for `n / (N + 1)` of
/// the keys; and every change brings the newcomer in.
#[test]
fn adding_a_candidate_moves_the_expected_fraction() {
    let h = flat(64);
    let trials = 20_000;
    let weighted = Candidates::new(
        1,
        (0..20u64).map(|id| Candidate {
            id,
            node: id,
            weight: 1 + (id % 4) as u32,
        }),
    );
    let equal = Candidates::new(
        1,
        (0..30u64).map(|id| Candidate {
            id,
            node: id,
            weight: 1,
        }),
    );
    let total = |c: &Candidates| c.members().iter().map(|m| f64::from(m.weight)).sum::<f64>();
    for (c, joining, n, expected) in [
        (
            &weighted,
            Candidate {
                id: 50,
                node: 50,
                weight: 3,
            },
            1,
            3.0 / (total(&weighted) + 3.0),
        ),
        (
            &equal,
            Candidate {
                id: 50,
                node: 50,
                weight: 1,
            },
            3,
            3.0 / 31.0,
        ),
    ] {
        let after = with(c, joining);
        let mut moved = 0;
        for key in keys(trials) {
            let old = select(&key, c, &h, Scope::Root, Order::Global, Count::N(n)).chosen;
            let new = select(&key, &after, &h, Scope::Root, Order::Global, Count::N(n)).chosen;
            if old != new {
                moved += 1;
                assert!(new.contains(&joining.id), "a change without the newcomer");
            }
        }
        assert_binomial(
            &format!("N({n}) after a join"),
            moved,
            trials as usize,
            expected,
        );
    }
}
