//! Placement over many nodes: how evenly keys spread, how few move when
//! nodes come and go, and how weights and needs shape the choice.

use crate::report::{Limit, Report};
use crate::{Args, key, salt, spread};
use noxerve_placement::{Needs, Profile, View, WorkerId, place, place_on};
use std::collections::BTreeSet;

pub fn run(args: &Args, r: &mut Report) {
    load_balance(args, r);
    churn(args, r);
    rebalance(args, r);
    weights_and_needs(args, r);
}

fn load_balance(args: &Args, r: &mut Report) {
    let view = View::new(1, 0..args.nodes);
    let mut counts = vec![0u64; args.nodes as usize];
    for i in 0..args.keys {
        for w in place(&salt(), &view, b"sim", &key(i), args.replicas) {
            counts[w as usize] += 1;
        }
    }
    let (max, min, cv) = spread(&counts);
    let per_node = args.keys as f64 * args.replicas as f64 / args.nodes as f64;
    // With per_node keys per node, counts are close to Poisson: the expected
    // coefficient of variation is 1/sqrt(per_node). Allow 25% above that.
    let expected_cv = 1.0 / per_node.sqrt();
    r.add(
        "load balance",
        "keys per node (mean)",
        per_node,
        "",
        Limit::Report,
    );
    r.add(
        "load balance",
        "coefficient of variation",
        cv,
        "",
        Limit::AtMost(expected_cv * 1.25),
    );
    r.add(
        "load balance",
        "busiest node / mean",
        max,
        "×",
        Limit::AtMost(1.0 + 5.0 * expected_cv),
    );
    r.add(
        "load balance",
        "idlest node / mean",
        min,
        "×",
        Limit::AtLeast((1.0 - 5.0 * expected_cv).max(0.0)),
    );
}

fn churn(args: &Args, r: &mut Report) {
    let n = args.nodes;
    let before = View::new(1, 0..n);
    let gone: WorkerId = n / 2;
    let after_leave = View::new(2, (0..n).filter(|&w| w != gone));
    let joined = (n / 100).max(1);
    let after_join = View::new(3, 0..n + joined);

    let (mut moved_leave, mut wrong_leave, mut moved_join, mut wrong_join) =
        (0u64, 0u64, 0u64, 0u64);
    for i in 0..args.keys {
        let k = key(i);
        let old = place(&salt(), &before, b"sim", &k, args.replicas);
        let left = place(&salt(), &after_leave, b"sim", &k, args.replicas);
        if old != left {
            moved_leave += 1;
            if !old.contains(&gone) {
                wrong_leave += 1;
            }
        }
        let old1 = old[0];
        let new1 = place(&salt(), &after_join, b"sim", &k, 1)[0];
        if old1 != new1 {
            moved_join += 1;
            if new1 < n {
                wrong_join += 1;
            }
        }
    }
    let keys = args.keys as f64;
    let ideal_leave = args.replicas as f64 / n as f64;
    let ideal_join = joined as f64 / (n + joined) as f64;
    r.add(
        "churn",
        "one node leaves: keys changed",
        moved_leave as f64 / keys,
        "",
        Limit::AtMost(ideal_leave * 1.5 + 0.001),
    );
    r.add(
        "churn",
        "one node leaves: changes not involving it",
        wrong_leave as f64,
        "keys",
        Limit::AtMost(0.0),
    );
    r.add(
        "churn",
        format!("{joined} nodes join: owners changed"),
        moved_join as f64 / keys,
        "",
        Limit::AtMost(ideal_join * 1.5 + 0.001),
    );
    r.add(
        "churn",
        "nodes join: moves to an old node",
        wrong_join as f64,
        "keys",
        Limit::AtMost(0.0),
    );
}

/// A tenth of the nodes is replaced at once: they leave, and as many new
/// ones join. Every replica on a node that left must move; rendezvous
/// hashing also moves the replicas the new nodes win, and nothing else.
fn rebalance(args: &Args, r: &mut Report) {
    const S: &str = "rebalance";
    let n = args.nodes;
    let k = args.replicas;
    let replaced = (n / 10).max(1);
    // The nodes that leave are spread over the id range.
    let leaving: BTreeSet<WorkerId> = (0..replaced).map(|i| i * n / replaced).collect();
    let before = View::new(1, 0..n);
    let after = View::new(2, (0..n + replaced).filter(|w| !leaving.contains(w)));
    let (mut moved, mut stray) = (0u64, 0u64);
    let keys = args.keys.min(20_000);
    for i in 0..keys {
        let old = place(&salt(), &before, b"sim", &key(i), k);
        let new = place(&salt(), &after, b"sim", &key(i), k);
        let lost = old.iter().filter(|w| leaving.contains(w)).count();
        for w in &new {
            if !old.contains(w) {
                moved += 1;
                // A node that was there before may enter a key's set only to
                // replace a node that left.
                if *w < n && lost == 0 {
                    stray += 1;
                }
            }
        }
    }
    let slots = (u64::from(keys) * k as u64) as f64;
    // Each replica moves if its node left (share l), or else if a new node
    // outranks it (share j of the new view): l + (1 - l) × j.
    let l = replaced as f64 / n as f64;
    let j = replaced as f64 / n as f64;
    let expected = l + (1.0 - l) * j;
    r.add(
        S,
        format!("{replaced} of {n} nodes replaced: replicas moved"),
        moved as f64 / slots,
        "",
        Limit::AtMost(expected * 1.1 + 0.001),
    );
    r.add(
        S,
        "the least any placement must move",
        l.max(j),
        "",
        Limit::Report,
    );
    r.add(
        S,
        "replicas moved to an old node without a departure in their set",
        stray as f64,
        "",
        Limit::AtMost(0.0),
    );
}

fn weights_and_needs(args: &Args, r: &mut Report) {
    let n = args.nodes;
    // Every tenth node is a big GPU node with weight 4.
    let big = Profile {
        weight: 4,
        cluster: Some("a".into()),
        features: ["gpu".to_string()].into(),
        amounts: [("ram-mb".to_string(), 64_000)].into(),
    };
    let small = Profile {
        weight: 1,
        cluster: Some("b".into()),
        features: BTreeSet::new(),
        amounts: [("ram-mb".to_string(), 4_000)].into(),
    };
    let profile = |w: WorkerId| if w.is_multiple_of(10) { &big } else { &small };
    let nodes: Vec<(WorkerId, &Profile)> = (0..n).map(|w| (w, profile(w))).collect();
    let keys = args.keys.min(50_000);

    let mut big_wins = 0u64;
    for i in 0..keys {
        let w = place_on(
            &salt(),
            nodes.iter().copied(),
            &Needs::default(),
            b"sim",
            &key(i),
            1,
        )[0];
        if w.is_multiple_of(10) {
            big_wins += 1;
        }
    }
    let big_count = n.div_ceil(10) as f64;
    let expected = big_count * 4.0 / (big_count * 4.0 + (n as f64 - big_count));
    let share = big_wins as f64 / keys as f64;
    r.add(
        "weights",
        "share won by weight-4 nodes",
        share,
        "",
        Limit::Report,
    );
    r.add(
        "weights",
        "error vs. weighted share",
        (share - expected).abs() / expected,
        "",
        Limit::AtMost(0.05),
    );

    let needs = Needs {
        features: ["gpu".to_string()].into(),
        at_least: [("ram-mb".to_string(), 32_000)].into(),
    };
    let mut misplaced = 0u64;
    let mut counts = vec![0u64; n as usize];
    for i in 0..keys {
        for w in place_on(
            &salt(),
            nodes.iter().copied(),
            &needs,
            b"sim",
            &key(i),
            args.replicas,
        ) {
            if !w.is_multiple_of(10) {
                misplaced += 1;
            }
            counts[w as usize] += 1;
        }
    }
    let gpu_counts: Vec<u64> = counts.iter().copied().step_by(10).collect();
    let (max, _, _) = spread(&gpu_counts);
    r.add(
        "needs",
        "work on nodes that lack the needs",
        misplaced as f64,
        "keys",
        Limit::AtMost(0.0),
    );
    r.add(
        "needs",
        "busiest eligible node / mean",
        max,
        "×",
        Limit::AtMost(1.5),
    );
}
