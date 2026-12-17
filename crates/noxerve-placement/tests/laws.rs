//! Law tests for the runtime primitives this crate implements: one property
//! test per law, named after the law, with the law stated in its doc
//! comment.
//!
//! - R5 placement: `place` and `place_on` are pure functions of the view,
//!   return distinct members, respect needs and move only the keys a
//!   joining or leaving member wins or loses (rendezvous hashing).
//! - R5 placement with load: bounded loads equals the rendezvous first
//!   rank under equal load, never fills a member past ⌈c × mean⌉, and is
//!   deterministic; the power of two choices picks only members of the
//!   view, and is deterministic for a seed.
//! - R6 fan-out tree: every member appears exactly once, the depth is
//!   logarithmic, the tree depends only on the view, the sender and the
//!   key, and the relay delivers each message at most once.
//!
//! The other runtime primitives are tested in `noxerve-replication`.
//! Identifiers come from small ranges so that duplicates and collisions are
//! frequent; case counts keep the whole file to a few seconds.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use noxerve_placement::balance::{
    LoadBound, Loads, bounded, bounded_order, call_pair, two_choices,
};
use noxerve_placement::draw::{DrawKey, NodeDraws, Purpose, draw, index};
use noxerve_placement::fanout::relay::{Message, Output, Relay, RelayConfig};
use noxerve_placement::fanout::{FanoutPlan, FanoutTree, children};
use noxerve_placement::{GroupSalt, Needs, Profile, View, WorkerId, place, place_on};
use proptest::prelude::*;

const CASES: u32 = 256;

fn salt() -> GroupSalt {
    GroupSalt::derive(b"law tests")
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn members() -> impl Strategy<Value = Vec<WorkerId>> {
    prop::collection::vec(0u64..40, 0..16)
}

fn key() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..4)
}

fn names(bits: u8, all: &[&str]) -> BTreeSet<String> {
    all.iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, f)| f.to_string())
        .collect()
}

fn profile() -> impl Strategy<Value = Profile> {
    (0u32..4, 0u8..4, prop::option::of(0u64..4)).prop_map(|(weight, features, ram)| Profile {
        weight,
        cluster: None,
        features: names(features, &["gpu", "disk"]),
        amounts: ram.map(|r| ("ram".to_string(), r)).into_iter().collect(),
    })
}

fn needs() -> impl Strategy<Value = Needs> {
    (0u8..4, prop::option::of(0u64..4)).prop_map(|(features, ram)| Needs {
        features: names(features, &["gpu", "disk"]),
        at_least: ram.map(|r| ("ram".to_string(), r)).into_iter().collect(),
    })
}

/// Nodes with profiles; identifiers repeat often.
fn nodes() -> impl Strategy<Value = Vec<(WorkerId, Profile)>> {
    prop::collection::vec((0u64..8, profile()), 0..10)
}

/// Nodes with distinct identifiers, as the specification requires of a
/// caller.
fn distinct_nodes() -> impl Strategy<Value = Vec<(WorkerId, Profile)>> {
    prop::collection::btree_map(0u64..40, profile(), 0..10).prop_map(|m| m.into_iter().collect())
}

fn run_place_on(
    nodes: &[(WorkerId, Profile)],
    needs: &Needs,
    key: &[u8],
    k: usize,
) -> Vec<WorkerId> {
    place_on(
        &salt(),
        nodes.iter().map(|(id, p)| (*id, p)),
        needs,
        b"law",
        key,
        k,
    )
}

fn without(ranking: &[WorkerId], m: WorkerId) -> Vec<WorkerId> {
    ranking.iter().copied().filter(|&w| w != m).collect()
}

fn is_distinct(ranking: &[WorkerId]) -> bool {
    ranking.iter().collect::<BTreeSet<_>>().len() == ranking.len()
}

// ---------------------------------------------------------------------------
// R5 placement
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R5: `place` is a pure, deterministic function of the view's member
    /// set, the domain, the key and k: the order of the members, duplicates
    /// among them and the epoch do not enter it.
    #[test]
    fn place_is_a_pure_function_of_the_view(
        (m, shuffled) in members().prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
        key in key(),
        k in 0usize..8,
        epochs in (any::<u64>(), any::<u64>()),
    ) {
        let a = View::new(epochs.0, m.iter().copied());
        let b = View::new(epochs.1, shuffled.iter().chain(&shuffled).copied());
        let first = place(&salt(), &a, b"law", &key, k);
        prop_assert_eq!(&first, &place(&salt(), &a, b"law", &key, k));
        prop_assert_eq!(&first, &place(&salt(), &b, b"law", &key, k));
    }

    /// R5: `place` returns min(k, n) distinct members of the view.
    #[test]
    fn place_returns_k_distinct_members(m in members(), key in key(), k in 0usize..20) {
        let view = View::new(1, m);
        let got = place(&salt(), &view, b"law", &key, k);
        prop_assert_eq!(got.len(), k.min(view.members().len()));
        prop_assert!(is_distinct(&got));
        prop_assert!(got.iter().all(|&w| view.contains(w)));
    }

    /// R5: the top k is a prefix of the full ranking: place(V, k) =
    /// place(V, n)[..k].
    #[test]
    fn place_is_a_prefix_of_the_full_ranking(m in members(), key in key(), k in 0usize..20) {
        let view = View::new(1, m);
        let n = view.members().len();
        let full = place(&salt(), &view, b"law", &key, n);
        prop_assert_eq!(&place(&salt(), &view, b"law", &key, k)[..], &full[..k.min(n)]);
    }

    /// R5: minimal disruption (rendezvous): when member m leaves, the
    /// others keep their order: place(V \ {m}) = place(V) without m. So a
    /// key moves only if m held it.
    #[test]
    fn removing_a_member_moves_only_its_keys(m in members(), pick in any::<prop::sample::Index>(), key in key(), k in 1usize..6) {
        let view = View::new(1, m);
        prop_assume!(!view.members().is_empty());
        let gone = *pick.get(view.members());
        let after = View::new(2, without(view.members(), gone));
        let n = view.members().len();
        prop_assert_eq!(
            place(&salt(), &after, b"law", &key, n),
            without(&place(&salt(), &view, b"law", &key, n), gone)
        );
        let old = place(&salt(), &view, b"law", &key, k);
        let new = place(&salt(), &after, b"law", &key, k);
        if !old.contains(&gone) {
            prop_assert_eq!(new, old);
        }
    }

    /// R5: minimal disruption (rendezvous): when member m joins, it is
    /// inserted into each key's ranking and the others keep their order; a
    /// key's top k changes only if m enters it.
    #[test]
    fn adding_a_member_moves_only_the_keys_it_wins(m in members(), joining in 40u64..50, key in key(), k in 1usize..6) {
        let view = View::new(1, m);
        let after = View::new(2, view.members().iter().copied().chain([joining]));
        let n = after.members().len();
        prop_assert_eq!(
            without(&place(&salt(), &after, b"law", &key, n), joining),
            place(&salt(), &view, b"law", &key, n)
        );
        let old = place(&salt(), &view, b"law", &key, k);
        let new = place(&salt(), &after, b"law", &key, k);
        if new != old {
            prop_assert!(new.contains(&joining));
        }
    }

    /// R5: `place_on` returns no duplicates, even when the input names a
    /// node twice.
    #[test]
    fn place_on_returns_no_duplicates(nodes in nodes(), needs in needs(), key in key(), k in 0usize..12) {
        let got = run_place_on(&nodes, &needs, &key, k);
        prop_assert!(is_distinct(&got), "{:?}", got);
    }

    /// R5: `place_on` is a pure, deterministic function of its nodes: the
    /// order in which they are given does not enter it.
    #[test]
    fn place_on_is_independent_of_node_order(
        (nodes, shuffled) in nodes().prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
        needs in needs(),
        key in key(),
        k in 0usize..12,
    ) {
        let first = run_place_on(&nodes, &needs, &key, k);
        prop_assert_eq!(&first, &run_place_on(&nodes, &needs, &key, k));
        prop_assert_eq!(&first, &run_place_on(&shuffled, &needs, &key, k));
    }

    /// R5: `[needs]` are respected: every node `place_on` returns has a
    /// profile that meets the needs (weight above 0, every feature, every
    /// amount).
    #[test]
    fn place_on_respects_needs(nodes in nodes(), needs in needs(), key in key(), k in 0usize..12) {
        for id in run_place_on(&nodes, &needs, &key, k) {
            prop_assert!(nodes.iter().any(|(n, p)| *n == id && needs.met_by(p)), "{id}");
        }
    }

    /// R5: `place_on` returns min(k, eligible) distinct nodes: k distinct
    /// results whenever k is at most the number of eligible nodes.
    #[test]
    fn place_on_returns_k_distinct_when_k_is_at_most_eligible(nodes in nodes(), needs in needs(), key in key(), k in 0usize..12) {
        let eligible: BTreeSet<WorkerId> = nodes.iter().filter(|(_, p)| needs.met_by(p)).map(|(id, _)| *id).collect();
        let got = run_place_on(&nodes, &needs, &key, k);
        prop_assert_eq!(got.len(), k.min(eligible.len()));
        prop_assert!(is_distinct(&got));
    }

    /// R5: minimal disruption with weights: a node that joins is inserted
    /// into each key's ranking and the others keep their order.
    #[test]
    fn place_on_adding_a_node_moves_only_the_keys_it_wins(nodes in distinct_nodes(), joining in profile(), key in key()) {
        let needs = Needs::default();
        let mut after = nodes.clone();
        after.push((99, joining));
        prop_assert_eq!(
            without(&run_place_on(&after, &needs, &key, usize::MAX), 99),
            run_place_on(&nodes, &needs, &key, usize::MAX)
        );
    }
}

// ---------------------------------------------------------------------------
// R5 placement with load: bounded loads and two choices
// ---------------------------------------------------------------------------

/// c between 1 and 3, in thousandths.
fn bound() -> impl Strategy<Value = LoadBound> {
    (1000u64..3000).prop_map(|m| LoadBound::new(m as f64 / 1000.0))
}

/// Loads by member, from small ranges.
fn loads_of(view: &View, raw: &[u64]) -> BTreeMap<WorkerId, u64> {
    view.members()
        .iter()
        .zip(raw.iter().cycle())
        .map(|(&w, &l)| (w, l))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R5 with load: with equal load on every member, bounded loads gives
    /// exactly the rendezvous first rank, so key affinity holds whenever no
    /// member is overloaded.
    #[test]
    fn bounded_loads_with_equal_load_is_the_first_rank(
        m in members(), key in key(), load in 0u64..50, c in bound(),
    ) {
        let view = View::new(1, m);
        let ranked = place(&salt(), &view, b"law", &key, view.members().len());
        prop_assert_eq!(bounded(&ranked, |_| load, c), ranked.first().copied());
        let order = bounded_order(&ranked, |_| load, c);
        prop_assert_eq!(order, ranked);
    }

    /// R5 with load: after any stream of assignments by bounded loads, from
    /// any starting load, no member that took a call holds more than
    /// ⌈c × mean⌉, the mean taken over the final loads.
    #[test]
    fn bounded_loads_never_exceeds_the_bound(
        m in members(), start in prop::collection::vec(0u64..4, 1..16),
        keys in prop::collection::vec(key(), 1..200), c in bound(),
    ) {
        let view = View::new(1, m);
        prop_assume!(!view.members().is_empty());
        let mut load = loads_of(&view, &start);
        let mut took = BTreeSet::new();
        for key in &keys {
            let ranked = place(&salt(), &view, b"law", key, view.members().len());
            let w = bounded(&ranked, |w| load[&w], c).expect("a member");
            *load.get_mut(&w).expect("in the view") += 1;
            took.insert(w);
        }
        let total: u64 = load.values().sum();
        let cap = c.capacity(total, view.members().len());
        for w in took {
            prop_assert!(load[&w] <= cap, "member {w} holds {} > {cap}", load[&w]);
        }
    }

    /// R5 with load: bounded loads is deterministic: the same ranking and
    /// loads give the same choice and order, and the choice is a member of
    /// the ranking.
    #[test]
    fn bounded_loads_is_deterministic(
        m in members(), raw in prop::collection::vec(0u64..10, 1..16), key in key(), c in bound(),
    ) {
        let view = View::new(1, m);
        let load = loads_of(&view, &raw);
        let ranked = place(&salt(), &view, b"law", &key, view.members().len());
        let first = bounded_order(&ranked, |w| load[&w], c);
        prop_assert_eq!(&first, &bounded_order(&ranked, |w| load[&w], c));
        prop_assert_eq!(first.len(), ranked.len());
        prop_assert!(is_distinct(&first));
        prop_assert_eq!(first.first().copied(), bounded(&ranked, |w| load[&w], c));
    }

    /// R5 with load: the power of two choices never picks a member outside
    /// the view, whether or not the caller's own worker is a candidate and
    /// whether or not it is in the view.
    #[test]
    fn two_choices_picks_only_members_of_the_view(
        m in members(), local in prop::option::of(0u64..45), raw in prop::collection::vec(0u64..10, 1..16),
        seed in any::<u64>(), draws in 1usize..20,
    ) {
        let view = View::new(1, m);
        let load = loads_of(&view, &raw);
        let cost = |w: WorkerId| load.get(&w).copied().unwrap_or(1000) as f64;
        let key = DrawKey::derive(&seed.to_be_bytes());
        for attempt in 0..draws as u32 {
            match two_choices(view.members(), local, cost, call_pair(&key, b"call", attempt)) {
                Some(w) => prop_assert!(view.contains(w), "{w} is not in the view"),
                None => prop_assert!(view.members().is_empty()),
            }
        }
    }

    /// R5 with load: the power of two choices is deterministic: the same
    /// members, costs, seed and call give the same choice for each attempt,
    /// with the costs a caller's `Loads` computes from the same
    /// observations.
    #[test]
    fn two_choices_is_deterministic_for_a_seed(
        m in members(), local in prop::option::of(0u64..40), seed in any::<u64>(),
        calls in prop::collection::vec((0u64..40, 0u64..300, any::<bool>()), 0..30),
    ) {
        let view = View::new(1, m);
        let observe = || {
            let mut loads = Loads::default();
            let mut now = Duration::ZERO;
            for &(w, ms, ok) in &calls {
                now += Duration::from_millis(ms);
                loads.begin(w);
                if ok {
                    loads.end(w, now, Duration::from_millis(ms), true);
                }
            }
            (loads, now)
        };
        let run = || {
            let (loads, now) = observe();
            let key = DrawKey::derive(&seed.to_be_bytes());
            (0..10)
                .map(|a| loads.choose(view.members(), local, now, call_pair(&key, b"call", a)))
                .collect::<Vec<_>>()
        };
        prop_assert_eq!(run(), run());
    }
}

// ---------------------------------------------------------------------------
// R5 draws by pedigree
// ---------------------------------------------------------------------------

/// A pedigree, as a short byte string, and a purpose.
fn position() -> impl Strategy<Value = (Vec<u8>, usize, u64)> {
    (
        prop::collection::vec(any::<u8>(), 0..24),
        0..Purpose::ALL.len(),
        any::<u64>(),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R5, draws: a call's draws do not change when other calls are drawn
    /// first. A draw is a function of the seed and its position (pedigree,
    /// purpose, counter) only, so drawing any other positions before it, in
    /// any order, leaves it as it was; so does a choice made from it.
    #[test]
    fn draws_do_not_depend_on_other_draws(
        seed in any::<u64>(), mine in position(), others in prop::collection::vec(position(), 0..20),
        m in members(), attempts in 1u32..4,
    ) {
        let key = DrawKey::derive(&seed.to_be_bytes());
        let (pedigree, purpose, counter) = &mine;
        let alone = draw(&key, pedigree, Purpose::ALL[*purpose], *counter);
        let view = View::new(1, m);
        let cost = |w: WorkerId| (w % 7) as f64;
        let choose = |a| two_choices(view.members(), None, cost, call_pair(&key, pedigree, a));
        let chosen: Vec<_> = (0..attempts).map(choose).collect();
        // Other calls draw, in the order given and then in reverse.
        for order in [others.clone(), others.iter().rev().cloned().collect()] {
            for (p, u, c) in &order {
                let _ = draw(&key, p, Purpose::ALL[*u], *c);
                let _ = two_choices(view.members(), None, cost, call_pair(&key, p, 0));
            }
            prop_assert_eq!(draw(&key, pedigree, Purpose::ALL[*purpose], *counter), alone);
            prop_assert_eq!((0..attempts).map(choose).collect::<Vec<_>>(), chosen.clone());
        }
    }

    /// R5, draws: positions that differ draw apart. Two draws that differ
    /// in pedigree, purpose or counter are equal only by a 64-bit
    /// collision, and the length prefixes keep a pedigree and a purpose
    /// from running into each other.
    #[test]
    fn distinct_positions_draw_apart(seed in any::<u64>(), a in position(), b in position()) {
        prop_assume!(a != b);
        let key = DrawKey::derive(&seed.to_be_bytes());
        prop_assert_ne!(
            draw(&key, &a.0, Purpose::ALL[a.1], a.2),
            draw(&key, &b.0, Purpose::ALL[b.1], b.2)
        );
    }

    /// R5, draws: an index is in range, and the node loop's streams of one
    /// purpose in one round do not depend on the streams of other purposes
    /// taken before them.
    #[test]
    fn node_streams_are_their_own(
        seed in any::<u64>(), node in any::<u64>(), incarnation in any::<u64>(),
        round in 0u64..1_000_000, before in prop::collection::vec(0..Purpose::ALL.len(), 0..8),
        n in 1usize..64,
    ) {
        let key = DrawKey::derive(&seed.to_be_bytes());
        let mut plain = NodeDraws::new(key.clone(), node, incarnation);
        plain.set_round(round);
        let mut busy = NodeDraws::new(key, node, incarnation);
        busy.set_round(round);
        for &u in &before {
            if Purpose::ALL[u] != Purpose::Peers {
                let _ = busy.stream(Purpose::ALL[u]);
            }
        }
        let x = plain.stream(Purpose::Peers).next_u64();
        prop_assert_eq!(busy.stream(Purpose::Peers).next_u64(), x);
        prop_assert!(index(x, n) < n);
    }
}

#[test]
fn draws_spread_evenly() {
    // Over 16 buckets, 16,000 draws of consecutive counters: each bucket
    // within 15% of its share.
    let key = DrawKey::derive(b"spread");
    let mut counts = [0u32; 16];
    for c in 0..16_000 {
        counts[index(draw(&key, b"call", Purpose::TwoChoices, c), 16)] += 1;
    }
    assert!(
        counts.iter().all(|&c| (850..1150).contains(&c)),
        "{counts:?}"
    );
}

// ---------------------------------------------------------------------------
// R6 fan-out tree
// ---------------------------------------------------------------------------

fn cluster_of(clusters: u64) -> impl Fn(WorkerId) -> Option<String> {
    move |w| (clusters > 0).then(|| format!("cluster-{}", w % clusters))
}

fn plan(view: &View, clusters: u64) -> FanoutPlan {
    if clusters == 0 {
        FanoutPlan::new(&salt(), view)
    } else {
        FanoutPlan::with_clusters(&salt(), view, cluster_of(clusters))
    }
}

/// The smallest d with f^d ≥ n: ⌈log_f n⌉.
fn ceil_log(f: usize, n: usize) -> usize {
    let (mut d, mut reach) = (0, 1usize);
    while reach < n {
        reach = reach.saturating_mul(f);
        d += 1;
    }
    d
}

fn tree_case() -> impl Strategy<Value = (Vec<WorkerId>, WorkerId, Vec<u8>, usize, u64)> {
    (
        prop::collection::vec(0u64..200, 1..80),
        0u64..210,
        key(),
        0usize..7,
        0u64..4,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R6: each live member appears exactly once: the tree holds the view's
    /// members and the sender, the sender is the root, every other member
    /// has exactly one parent, and nobody has more than f children.
    #[test]
    fn fanout_tree_has_each_member_exactly_once((m, sender, key, f, clusters) in tree_case()) {
        let view = View::new(1, m);
        let tree = plan(&view, clusters).tree(sender, &key, f);
        let mut expected: BTreeSet<WorkerId> = view.members().iter().copied().collect();
        expected.insert(sender);
        prop_assert_eq!(tree.len(), expected.len());
        prop_assert_eq!(tree.members().iter().copied().collect::<BTreeSet<_>>(), expected);
        prop_assert_eq!(tree.sender(), sender);
        let mut copies: BTreeMap<WorkerId, usize> = BTreeMap::new();
        for &w in tree.members() {
            let kids = tree.children(w);
            prop_assert!(kids.len() <= f.max(1));
            for &c in kids {
                *copies.entry(c).or_default() += 1;
                prop_assert_eq!(tree.parent(c), Some(w));
            }
        }
        prop_assert!(!copies.contains_key(&sender));
        prop_assert_eq!(copies.len(), tree.len() - 1);
        prop_assert!(copies.values().all(|&c| c == 1));
    }

    /// R6: the depth is bounded by ⌈log_f n⌉ + c: without clusters, at most
    /// ⌈log_f n⌉ (c = 0) for f ≥ 2, and a chain of n − 1 for f = 1; with
    /// clusters, the heads' tree, one hop and a heap in the largest cluster
    /// (`FanoutTree::depth_bound`).
    #[test]
    fn fanout_tree_depth_is_logarithmic((m, sender, key, f, clusters) in tree_case()) {
        let view = View::new(1, m);
        let tree = plan(&view, clusters).tree(sender, &key, f);
        let n = tree.len();
        let f = f.max(1);
        if f == 1 {
            prop_assert_eq!(tree.depth(), n - 1);
        } else if clusters == 0 {
            prop_assert!(tree.depth() <= ceil_log(f, n), "depth {} for n {n}, f {f}", tree.depth());
        } else {
            let cluster = cluster_of(clusters);
            let mut sizes: BTreeMap<Option<String>, usize> = BTreeMap::new();
            for &w in view.members() {
                *sizes.entry(cluster(w)).or_default() += 1;
            }
            if !view.contains(sender) {
                sizes.insert(Some(format!("outside {sender}")), 1);
            }
            let largest = sizes.values().copied().max().unwrap_or(1);
            let bound = FanoutTree::depth_bound(sizes.len(), largest, f);
            prop_assert!(tree.depth() <= bound, "depth {} > {bound}", tree.depth());
        }
    }

    /// R6: the tree is deterministic for a given view and message id: every
    /// member that builds it, from the member list in any order, gets the
    /// same tree, and `children` agrees with it.
    #[test]
    fn fanout_tree_is_deterministic(
        ((m, sender, key, f, clusters), shuffled) in tree_case()
            .prop_flat_map(|c| { let m = c.0.clone(); (Just(c), Just(m).prop_shuffle()) }),
    ) {
        let view = View::new(1, m);
        let other = View::new(1, shuffled);
        let tree = plan(&view, clusters).tree(sender, &key, f);
        prop_assert_eq!(&tree, &plan(&other, clusters).tree(sender, &key, f));
        prop_assert_eq!(&tree, &plan(&view, clusters).tree(sender, &key, f));
        if clusters == 0 {
            for &me in tree.members() {
                prop_assert_eq!(&children(&salt(), &other, sender, &key, me, f)[..], tree.children(me));
            }
        }
    }
}

/// A delivery to the relay under test: from whom, which message, and how
/// many ticks of the relay came before it.
fn deliveries() -> impl Strategy<Value = Vec<(WorkerId, WorkerId, u64, u64)>> {
    prop::collection::vec((2u64..7, 2u64..7, 1u64..6, 0u64..4), 0..40)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R6: the relay delivers each message (sender, seq) at most once, under
    /// duplicated and reordered input, and every message it receives is
    /// delivered: the delivered set is a grow-only set.
    #[test]
    fn relay_delivers_each_message_at_most_once(input in deliveries(), seed in any::<u64>()) {
        let config = RelayConfig { fanout: 2, ..RelayConfig::default() };
        let draws = NodeDraws::new(DrawKey::derive(&seed.to_be_bytes()), 1, 1);
        let mut relay = Relay::new(1, FanoutPlan::new(&salt(), &View::new(1, 1..=6)), config, draws);
        let mut delivered: BTreeMap<(WorkerId, u64), usize> = BTreeMap::new();
        let mut received = BTreeSet::new();
        let mut count = |out: Vec<Output>| {
            for o in out {
                if let Output::Deliver { sender, seq, .. } = o {
                    *delivered.entry((sender, seq)).or_default() += 1;
                }
            }
        };
        for (from, sender, seq, ticks) in input {
            for _ in 0..ticks {
                count(relay.tick());
            }
            let payload: Arc<[u8]> = Arc::from(&[sender as u8, seq as u8][..]);
            count(relay.receive(from, Message::Data { sender, seq, payload }));
            received.insert((sender, seq));
        }
        while !relay.is_idle() {
            count(relay.tick());
        }
        prop_assert!(delivered.values().all(|&c| c == 1), "{:?}", delivered);
        prop_assert_eq!(delivered.keys().copied().collect::<BTreeSet<_>>(), received);
    }
}
