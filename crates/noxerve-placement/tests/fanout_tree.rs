//! Properties of broadcast trees: coverage, fan-out, depth, agreement and
//! load.

use noxerve_placement::fanout::{FanoutPlan, FanoutTree, children};
use noxerve_placement::{GroupSalt, View, WorkerId};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

fn salt() -> GroupSalt {
    GroupSalt::derive(b"fanout property tests")
}

/// Members are spread over `clusters` clusters; 0 means no clusters.
fn cluster_of(clusters: u64) -> impl Fn(WorkerId) -> Option<String> {
    move |w| (clusters > 0).then(|| format!("cluster-{}", (w / 7) % clusters))
}

/// Checks every structural guarantee of one tree.
fn check(tree: &FanoutTree, view: &View, sender: WorkerId, fanout: usize, clusters: u64) {
    let mut expected: BTreeSet<WorkerId> = view.members().iter().copied().collect();
    expected.insert(sender);

    // The root is the sender.
    assert_eq!(tree.sender(), sender);
    assert_eq!(tree.members()[0], sender);
    assert_eq!(tree.parent(sender), None);
    assert_eq!(tree.depth_of(sender), Some(0));

    // Exactly once: every member appears once, and every member but the
    // sender is the child of exactly one parent.
    let listed: BTreeSet<WorkerId> = tree.members().iter().copied().collect();
    assert_eq!(listed.len(), tree.len(), "no member twice");
    assert_eq!(listed, expected, "every member, and only members");
    let mut received: BTreeMap<WorkerId, usize> = BTreeMap::new();
    for &w in tree.members() {
        let kids = tree.children(w);
        // The fan-out bound.
        assert!(
            kids.len() <= fanout.max(1),
            "{w} has {} children",
            kids.len()
        );
        for &c in kids {
            *received.entry(c).or_default() += 1;
            assert_eq!(tree.parent(c), Some(w));
            assert_eq!(tree.depth_of(c), Some(tree.depth_of(w).unwrap() + 1));
        }
    }
    assert!(!received.contains_key(&sender), "nobody sends to the root");
    assert_eq!(received.len(), tree.len() - 1);
    assert!(received.values().all(|&n| n == 1), "exactly one copy each");

    // The depth bound.
    let n = tree.len();
    if clusters == 0 || fanout <= 1 {
        assert_eq!(tree.depth(), FanoutTree::heap_depth(n, fanout));
    } else {
        let cluster = cluster_of(clusters);
        let mut sizes: BTreeMap<Option<String>, usize> = BTreeMap::new();
        for &w in view.members() {
            *sizes.entry(cluster(w)).or_default() += 1;
        }
        if !view.contains(sender) {
            // A sender outside the view is a cluster of its own.
            sizes.insert(Some(format!("outside {sender}")), 1);
        }
        let largest = sizes.values().copied().max().unwrap_or(1);
        let bound = FanoutTree::depth_bound(sizes.len(), largest, fanout);
        assert!(tree.depth() <= bound, "depth {} > {bound}", tree.depth());
        if sizes.len() > 1 {
            assert_eq!(tree.cross_cluster_edges(), sizes.len() - 1);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn trees_cover_everyone_once_within_bounds(
        n in 1usize..300,
        fanout in 0usize..12,
        sender_pick in 0usize..400,
        key in proptest::collection::vec(any::<u8>(), 0..16),
        clusters in 0u64..5,
        epoch in 0u64..1000,
    ) {
        // Spread ids so they are not simply 0..n.
        let members: Vec<WorkerId> = (0..n as u64).map(|i| i * 3 + 11).collect();
        let view = View::new(epoch, members.iter().copied());
        // Mostly a member; sometimes a sender outside the view.
        let sender = members.get(sender_pick).copied().unwrap_or(5);
        let plan = if clusters == 0 {
            FanoutPlan::new(&salt(), &view)
        } else {
            FanoutPlan::with_clusters(&salt(), &view, cluster_of(clusters))
        };
        let tree = plan.tree(sender, &key, fanout);
        prop_assert_eq!(tree.epoch(), epoch);
        check(&tree, &view, sender, fanout, clusters);
    }

    #[test]
    fn every_member_computes_the_same_tree(
        n in 1usize..120,
        fanout in 1usize..10,
        seed in any::<u64>(),
        key in proptest::collection::vec(any::<u8>(), 0..16),
        clusters in 0u64..4,
    ) {
        let members: Vec<WorkerId> = (0..n as u64).map(|i| i.wrapping_mul(seed | 1)).collect();
        let view = View::new(1, members.iter().copied());
        let sender = view.members()[(seed % n as u64) as usize];
        // Each member builds its own plan, from the member list in its own
        // order: here, reversed.
        let own_view = View::new(1, members.iter().rev().copied());
        let make = |v: &View| if clusters == 0 {
            FanoutPlan::new(&salt(), v)
        } else {
            FanoutPlan::with_clusters(&salt(), v, cluster_of(clusters))
        };
        let reference = make(&view).tree(sender, &key, fanout);
        let other = make(&own_view).tree(sender, &key, fanout);
        prop_assert_eq!(&reference, &other);
        if clusters == 0 {
            for &me in view.members() {
                let mine = children(&salt(), &own_view, sender, &key, me, fanout);
                prop_assert_eq!(&mine[..], reference.children(me));
            }
        }
    }
}

#[test]
fn the_tree_changes_with_the_key() {
    let view = View::new(1, 0..100);
    let plan = FanoutPlan::new(&salt(), &view);
    let a = plan.tree(0, b"one", 4);
    let b = plan.tree(0, b"two", 4);
    assert_ne!(a.members(), b.members());
    assert_eq!(a, plan.tree(0, b"one", 4));
}

/// Forwarding counts (copies sent) per member over `keys` messages.
fn forwarding_counts(
    plan: &FanoutPlan,
    keys: u32,
    fanout: usize,
    sender: impl Fn(u32) -> WorkerId,
) -> BTreeMap<WorkerId, u64> {
    let mut counts: BTreeMap<WorkerId, u64> = plan.members().iter().map(|&w| (w, 0)).collect();
    for k in 0..keys {
        let tree = plan.tree(sender(k), &k.to_be_bytes(), fanout);
        for &w in tree.members() {
            *counts.get_mut(&w).unwrap() += tree.children(w).len() as u64;
        }
    }
    counts
}

fn spread(counts: impl Iterator<Item = u64>) -> (f64, f64, f64) {
    let counts: Vec<u64> = counts.collect();
    let mean = counts.iter().sum::<u64>() as f64 / counts.len() as f64;
    let max = *counts.iter().max().unwrap() as f64;
    let min = *counts.iter().min().unwrap() as f64;
    (mean, min / mean, max / mean)
}

/// With one sender, every other member forwards within 15% of the mean over
/// 10,000 messages. The sender always forwards `fanout` copies; that is the
/// cost of being the root.
#[test]
fn forwarding_load_is_even_for_one_sender() {
    let view = View::new(1, 0..200);
    let plan = FanoutPlan::new(&salt(), &view);
    let counts = forwarding_counts(&plan, 10_000, 8, |_| 0);
    assert_eq!(counts[&0], 80_000);
    let (mean, low, high) = spread(counts.iter().filter(|(w, _)| **w != 0).map(|(_, c)| *c));
    println!("one sender: mean {mean:.0} copies, min {low:.3}x, max {high:.3}x of the mean");
    assert!(low > 0.85 && high < 1.15, "min {low:.3}x, max {high:.3}x");
}

/// With senders rotating over the members, every member forwards within 15%
/// of the mean.
#[test]
fn forwarding_load_is_even_for_many_senders() {
    let view = View::new(1, 0..200);
    let plan = FanoutPlan::new(&salt(), &view);
    let counts = forwarding_counts(&plan, 10_000, 8, |k| {
        (k.wrapping_mul(2_654_435_761) % 200) as WorkerId
    });
    let (mean, low, high) = spread(counts.values().copied());
    println!("many senders: mean {mean:.0} copies, min {low:.3}x, max {high:.3}x of the mean");
    assert!(low > 0.85 && high < 1.15, "min {low:.3}x, max {high:.3}x");
}

/// With clusters, the extra cross-cluster copies rotate with the cluster's head;
/// within a cluster, members still forward within 25% of the cluster's mean.
#[test]
fn forwarding_load_with_clusters_is_even_within_each_cluster() {
    let view = View::new(1, 0..200);
    let cluster = |w: WorkerId| {
        Some(
            if w < 120 {
                "a"
            } else if w < 180 {
                "b"
            } else {
                "c"
            }
            .to_string(),
        )
    };
    let plan = FanoutPlan::with_clusters(&salt(), &view, cluster);
    let counts = forwarding_counts(&plan, 10_000, 8, |k| {
        (k.wrapping_mul(2_654_435_761) % 200) as WorkerId
    });
    for name in ["a", "b", "c"] {
        let (mean, low, high) = spread(
            counts
                .iter()
                .filter(|(w, _)| cluster(**w).as_deref() == Some(name))
                .map(|(_, c)| *c),
        );
        println!(
            "cluster {name}: mean {mean:.0} copies, min {low:.3}x, max {high:.3}x of the mean"
        );
        assert!(
            low > 0.75 && high < 1.25,
            "cluster {name}: min {low:.3}x, max {high:.3}x"
        );
    }
}
