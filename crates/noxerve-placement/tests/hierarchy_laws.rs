//! Law tests for the hierarchy, the subdominant ultrametric of a cost table
//! (`docs/foundations.md`, R11): one property test per law, named after the
//! law, with the law stated in its doc comment.
//!
//! The reference is the definition itself: the minimax path cost, computed
//! by a Floyd–Warshall closure over (min, max), not by the crate's spanning
//! tree. Tables are small and costs come from a small range, so equal costs,
//! missing pairs and several components are frequent.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::hierarchy::{Cost, Hierarchy, NodeId};
use proptest::prelude::*;

const CASES: u32 = 256;

/// Nodes that no table lists: alone, at `∞` from every other node.
const UNLISTED: [NodeId; 2] = [1000, 1001];

type Entry = (NodeId, NodeId, Cost);

fn cost() -> impl Strategy<Value = Cost> {
    prop_oneof![
        9 => (0u32..10).prop_map(Cost::Finite),
        1 => Just(Cost::Infinite),
    ]
}

/// Up to 8 nodes, and a table of entries between them, with repeated and
/// reversed pairs, pairs of a node with itself, and missing pairs.
fn table() -> impl Strategy<Value = (Vec<NodeId>, Vec<Entry>)> {
    (1usize..9).prop_flat_map(|m| {
        let nodes: Vec<NodeId> = (0..m as u64).map(|i| 3 * i + 1).collect();
        let pick = prop::sample::select(nodes.clone());
        let entries = prop::collection::vec((pick.clone(), pick, cost()), 0..(m * m + 1));
        (Just(nodes), entries)
    })
}

/// A complete table of finite costs between distinct nodes, as a matrix,
/// with a second one of the same shape.
fn two_complete_tables() -> impl Strategy<Value = (usize, Vec<u32>, Vec<u32>)> {
    (2usize..8).prop_flat_map(|m| {
        (
            Just(m),
            prop::collection::vec(0u32..20, m * m),
            prop::collection::vec(0u32..20, m * m),
        )
    })
}

fn complete(m: usize, raw: &[u32]) -> Vec<Entry> {
    let mut out = Vec::new();
    for a in 0..m {
        for b in a + 1..m {
            out.push((a as NodeId, b as NodeId, Cost::Finite(raw[a * m + b])));
        }
    }
    out
}

/// The cost table as the definition reads it: symmetric, the least entry of
/// a pair, `∞` where none is given, and 0 on the diagonal.
fn costs(nodes: &[NodeId], entries: &[Entry]) -> BTreeMap<(NodeId, NodeId), Cost> {
    let mut d = BTreeMap::new();
    for &a in nodes {
        for &b in nodes {
            d.insert((a, b), if a == b { Cost::ZERO } else { Cost::Infinite });
        }
    }
    for &(a, b, c) in entries {
        if a != b {
            for pair in [(a, b), (b, a)] {
                let held = d.get_mut(&pair).unwrap();
                *held = (*held).min(c);
            }
        }
    }
    d
}

/// The minimax path cost, by a Floyd–Warshall closure over (min, max).
fn minimax(nodes: &[NodeId], entries: &[Entry]) -> BTreeMap<(NodeId, NodeId), Cost> {
    let mut u = costs(nodes, entries);
    for &k in nodes {
        for &a in nodes {
            for &b in nodes {
                let through = u[&(a, k)].max(u[&(k, b)]);
                let held = u.get_mut(&(a, b)).unwrap();
                *held = (*held).min(through);
            }
        }
    }
    u
}

fn universe(nodes: &[NodeId]) -> Vec<NodeId> {
    nodes.iter().copied().chain(UNLISTED).collect()
}

fn radii() -> Vec<Cost> {
    (0..12)
        .map(Cost::Finite)
        .chain([Cost::Finite(u32::MAX), Cost::Infinite])
        .collect()
}

/// The nodes of `universe` inside `B(p, r)`.
fn ball_set(h: &Hierarchy, all: &[NodeId], p: NodeId, r: Cost) -> BTreeSet<NodeId> {
    let ball = h.ball(p, r);
    all.iter().copied().filter(|&q| ball.contains(q)).collect()
}

fn gap(a: Cost, b: Cost) -> u32 {
    match (a, b) {
        (Cost::Finite(a), Cost::Finite(b)) => a.abs_diff(b),
        _ => panic!("finite tables only"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// U1, below: `u ≤ d` for every pair.
    #[test]
    fn hierarchy_lies_below_the_costs((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        for ((a, b), d) in costs(&nodes, &entries) {
            prop_assert!(h.distance(a, b) <= d, "u({a}, {b}) = {:?} > {d:?}", h.distance(a, b));
        }
    }

    /// U2, strong triangle: `u(a, c) ≤ max(u(a, b), u(b, c))`, also through
    /// nodes the table does not list.
    #[test]
    fn hierarchy_satisfies_the_strong_triangle_inequality((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        for &a in &all {
            for &b in &all {
                for &c in &all {
                    prop_assert!(h.distance(a, c) <= h.distance(a, b).max(h.distance(b, c)));
                }
            }
        }
    }

    /// U3, deterministic: the hierarchy is a pure function of the cost table
    /// and the ids. The order of the nodes and of the entries, and entries
    /// repeated in either direction with a larger cost, change nothing.
    #[test]
    fn hierarchy_is_a_function_of_the_cost_table(
        (nodes, entries) in table(),
        seed in any::<u64>(),
        extra in 0u32..5,
    ) {
        let h = Hierarchy::from_costs(4, nodes.iter().copied(), entries.iter().copied());
        let mut shuffled_nodes = nodes.clone();
        let mut shuffled: Vec<Entry> = entries
            .iter()
            .flat_map(|&(a, b, c)| {
                let more = match c {
                    Cost::Finite(c) => Cost::Finite(c + extra),
                    Cost::Infinite => Cost::Infinite,
                };
                [(a, b, c), (b, a, more)]
            })
            .collect();
        // A fixed permutation from the seed: rotate, then reverse.
        let n = shuffled.len().max(1);
        shuffled.rotate_left((seed as usize) % n);
        shuffled.reverse();
        shuffled_nodes.rotate_left((seed as usize) % nodes.len());
        shuffled_nodes.extend(nodes.iter().copied());
        let g = Hierarchy::from_costs(4, shuffled_nodes, shuffled);
        prop_assert_eq!(&h, &g);
        let all = universe(&nodes);
        for &a in &all {
            for &b in &all {
                prop_assert_eq!(h.distance(a, b), g.distance(a, b));
            }
        }
    }

    /// U4, minimax paths: `u(a, b)` is the least, over paths from `a` to
    /// `b`, of the largest cost along the path, which is the largest edge on
    /// the spanning tree's path between them.
    #[test]
    fn hierarchy_is_the_minimax_path_cost((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        for ((a, b), u) in minimax(&nodes, &entries) {
            prop_assert_eq!(h.distance(a, b), u, "u({}, {})", a, b);
        }
        for &a in &nodes {
            for &b in &UNLISTED {
                prop_assert_eq!(h.distance(a, b), Cost::Infinite);
            }
        }
    }

    /// U5, stability: `max |u_d − u_d'| ≤ max |d − d'|`, so a small change of
    /// the costs moves the hierarchy little.
    #[test]
    fn hierarchy_is_stable_under_cost_changes((m, d1, d2) in two_complete_tables()) {
        let nodes: Vec<NodeId> = (0..m as u64).collect();
        let (e1, e2) = (complete(m, &d1), complete(m, &d2));
        let (h1, h2) = (
            Hierarchy::from_costs(1, nodes.iter().copied(), e1.iter().copied()),
            Hierarchy::from_costs(1, nodes.iter().copied(), e2.iter().copied()),
        );
        let bound = e1.iter().zip(&e2).map(|(a, b)| gap(a.2, b.2)).max().unwrap_or(0);
        for &a in &nodes {
            for &b in &nodes {
                prop_assert!(gap(h1.distance(a, b), h2.distance(a, b)) <= bound);
            }
        }
    }

    /// U6, nested or disjoint: `B(p, r) ∩ B(q, r') ∈ {∅, B(p, r), B(q, r')}`.
    #[test]
    fn clusters_are_nested_or_disjoint((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        let balls: BTreeSet<BTreeSet<NodeId>> = all
            .iter()
            .flat_map(|&p| radii().into_iter().map(move |r| (p, r)))
            .map(|(p, r)| ball_set(&h, &all, p, r))
            .collect();
        for a in &balls {
            for b in &balls {
                let meet: BTreeSet<_> = a.intersection(b).copied().collect();
                prop_assert!(meet.is_empty() || &meet == a || &meet == b);
            }
        }
    }

    /// U7, every point a centre: `q ∈ B(p, r) ⟹ B(q, r) = B(p, r)`; and the
    /// ball's height and least id are the same from every centre.
    #[test]
    fn every_point_of_a_cluster_is_its_centre((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        for &p in &all {
            for &r in &radii() {
                let ball = h.ball(p, r);
                for &q in all.iter().filter(|&&q| ball.contains(q)) {
                    let other = h.ball(q, r);
                    prop_assert!(other == ball);
                    prop_assert_eq!(other.height(), ball.height());
                    prop_assert_eq!(other.least(), ball.least());
                }
            }
        }
    }

    /// U8, monotone: `r ≤ r' ⟹ B(p, r) ⊆ B(p, r')`, and `p ∈ B(p, r)`.
    #[test]
    fn clusters_grow_with_the_radius((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        for &p in &all {
            let mut last = BTreeSet::new();
            for &r in &radii() {
                let now = ball_set(&h, &all, p, r);
                prop_assert!(now.contains(&p));
                prop_assert!(last.is_subset(&now));
                last = now;
            }
        }
    }

    /// U9, partition: for each radius, the balls of that radius partition
    /// the nodes: each lies in exactly one, and two are equal or disjoint.
    /// A ball's height is the largest distance inside it, and its least id
    /// its least node.
    #[test]
    fn clusters_of_one_radius_partition_the_nodes((nodes, entries) in table()) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        for &r in &radii() {
            let blocks: BTreeSet<BTreeSet<NodeId>> =
                all.iter().map(|&p| ball_set(&h, &all, p, r)).collect();
            let mut seen = BTreeSet::new();
            for block in &blocks {
                prop_assert!(block.is_disjoint(&seen));
                seen.extend(block.iter().copied());
            }
            prop_assert_eq!(seen, all.iter().copied().collect::<BTreeSet<_>>());
            for &p in &nodes {
                let ball = h.ball(p, r);
                if ball.is_root() {
                    continue;
                }
                let inside = ball.nodes();
                let widest = inside
                    .iter()
                    .flat_map(|&a| inside.iter().map(move |&b| (a, b)))
                    .map(|(a, b)| h.distance(a, b))
                    .max()
                    .unwrap();
                prop_assert_eq!(ball.height(), widest);
                prop_assert_eq!(ball.least(), inside.first().copied());
            }
        }
    }

    /// U10, nodes: when distinct nodes cost at least 1, as the node
    /// convention says, `B(p, 0)` is `p`'s node alone.
    #[test]
    fn radius_zero_is_the_node((nodes, entries) in table()) {
        let entries: Vec<Entry> = entries
            .into_iter()
            .map(|(a, b, c)| (a, b, c.max(Cost::Finite(1))))
            .collect();
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries);
        let all = universe(&nodes);
        for &p in &all {
            prop_assert_eq!(ball_set(&h, &all, p, Cost::ZERO), BTreeSet::from([p]));
            prop_assert_eq!(h.ball(p, Cost::ZERO).height(), Cost::ZERO);
        }
    }

    /// U11, cover: `cover(k)` is monotone in `k`; `B(p, cover(k))` holds at
    /// least `k` of the given nodes whenever `k` are given; no smaller
    /// radius does; and it is `∞` when fewer are given.
    #[test]
    fn cover_is_the_least_radius_holding_k(
        (nodes, entries) in table(),
        picks in prop::collection::vec(0usize..10, 0..10),
    ) {
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), entries.iter().copied());
        let all = universe(&nodes);
        let given: Vec<NodeId> = picks.iter().map(|&i| all[i % all.len()]).collect();
        for &p in &all {
            let mut last = Cost::ZERO;
            for k in 0..=given.len() + 1 {
                let r = h.cover(p, k, given.iter().copied());
                prop_assert!(r >= last);
                last = r;
                let holds = |r: Cost| {
                    let ball = h.ball(p, r);
                    given.iter().filter(|&&n| ball.contains(n)).count()
                };
                if k > given.len() {
                    prop_assert_eq!(r, Cost::Infinite);
                    continue;
                }
                prop_assert!(holds(r) >= k);
                if let Cost::Finite(f) = r
                    && f > 0
                {
                    prop_assert!(holds(Cost::Finite(f - 1)) < k);
                }
                if r == Cost::Infinite {
                    prop_assert!(holds(Cost::Finite(u32::MAX)) < k);
                }
            }
        }
    }

    /// U12, declared paths: for location paths, the declared cost `K + 1 −
    /// common prefix` is already an ultrametric, and the hierarchy is that
    /// cost; it equals the hierarchy of the full declared table.
    #[test]
    fn declared_paths_are_already_ultrametric(
        paths in prop::collection::btree_map(
            0u64..12,
            prop::collection::vec(prop::sample::select(vec!["a", "b", "c"]), 0..4),
            1..9,
        ),
    ) {
        let h = Hierarchy::from_paths(2, paths.iter().map(|(&n, p)| (n, p.clone())));
        let longest = paths.values().map(Vec::len).max().unwrap();
        let mut table = Vec::new();
        for (&a, pa) in &paths {
            for (&b, pb) in &paths {
                let expected = if a == b {
                    Cost::ZERO
                } else {
                    let common = pa.iter().zip(pb).take_while(|(x, y)| x == y).count();
                    Cost::Finite((longest + 1 - common) as u32)
                };
                prop_assert_eq!(h.distance(a, b), expected, "{:?} {:?}", pa, pb);
                if a < b {
                    table.push((a, b, expected));
                }
            }
        }
        prop_assert_eq!(h, Hierarchy::from_costs(2, paths.keys().copied(), table));
    }

    /// U13, factoring: every ultrametric `v` on another set, pulled back
    /// along a map `f` from the nodes that does not expand costs (`v(f a, f
    /// b) ≤ d(a, b)`), does not expand the hierarchy either: `v(f a, f b) ≤
    /// u(a, b)`. With `f` the identity, `u` is the largest ultrametric below
    /// `d`.
    #[test]
    fn ultrametrics_below_the_costs_lie_below_the_hierarchy(
        image in prop::collection::vec(
            (0u64..6, prop::collection::vec(prop::sample::select(vec!["a", "b"]), 0..3)),
            1..8,
        ),
        extra in prop::collection::vec(prop::option::of(0u32..4), 64),
    ) {
        // f sends node i to image[i].0, a point of an ultrametric space
        // given by location paths.
        let points = Hierarchy::from_paths(
            0,
            image.iter().map(|(point, path)| (*point, path.clone())),
        );
        let nodes: Vec<NodeId> = (0..image.len() as u64).collect();
        let v = |a: NodeId, b: NodeId| points.distance(image[a as usize].0, image[b as usize].0);
        // d is v plus a cost of its own on each pair, or no entry at all.
        let mut table = Vec::new();
        for &a in &nodes {
            for &b in nodes.iter().filter(|&&b| b > a) {
                if let (Some(more), Cost::Finite(base)) = (extra[(a * 8 + b) as usize % 64], v(a, b)) {
                    table.push((a, b, Cost::Finite(base + more)));
                }
            }
        }
        let h = Hierarchy::from_costs(1, nodes.iter().copied(), table);
        for &a in &nodes {
            for &b in &nodes {
                prop_assert!(v(a, b) <= h.distance(a, b));
            }
        }
    }
}
