//! The tree against a sorted set, and fetches between two copies.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::*;

const CONTEXT: &str = "noxerve 2026 tree tests";

/// Fetches into `own` every key of `other` it lacks, answering with at most
/// `few` keys a range. Returns how many exchanges it took and how many
/// ranges were asked about in all.
fn fetch(other: &Tree<u64>, own: &mut Tree<u64>, few: usize) -> (usize, usize) {
    let mut exchanges = 0;
    let mut ranges = 0;
    let Some(mut f) = Fetch::new(other.digest(), own) else {
        return (0, 0);
    };
    while !f.is_done() {
        let asks = f.asks();
        assert!(!asks.is_empty(), "a fetch that is not done asks");
        exchanges += 1;
        ranges += asks.len();
        for range in asks {
            let part = other.part(&range, few);
            for key in f
                .take(own, range, part)
                .expect("an answer of an unchanged copy checks")
            {
                own.insert(key);
            }
        }
    }
    (exchanges, ranges)
}

#[test]
fn a_set_has_one_digest_whatever_order_its_keys_came_in() {
    let keys: Vec<u64> = (0..200).map(|i| i * 7919 % 1009).collect();
    let forward = Tree::of(CONTEXT, keys.iter().copied());
    let backward = Tree::of(CONTEXT, keys.iter().rev().copied());
    assert_eq!(forward, backward);
    assert_eq!(forward.digest(), backward.digest());
    assert_eq!(forward.len(), 200);
}

#[test]
fn the_empty_set_a_key_and_two_keys_differ() {
    let none = Tree::<u64>::new(CONTEXT);
    let one = Tree::of(CONTEXT, [1]);
    let two = Tree::of(CONTEXT, [1, 2]);
    assert_ne!(none.digest(), one.digest());
    assert_ne!(one.digest(), two.digest());
    assert_ne!(
        none.digest(),
        Tree::<u64>::new("noxerve 2026 another context").digest()
    );
    assert!(none.is_empty());
}

#[test]
fn a_key_removed_leaves_the_tree_of_the_rest() {
    let mut tree = Tree::of(CONTEXT, 0..50u64);
    assert!(tree.remove(&17));
    assert!(!tree.remove(&17));
    assert!(!tree.contains(&17));
    assert_eq!(tree, Tree::of(CONTEXT, (0..50u64).filter(|&k| k != 17)));
    assert!(!tree.insert(3));
    assert!(tree.insert(17));
    assert_eq!(tree, Tree::of(CONTEXT, 0..50u64));
}

#[test]
fn a_tree_with_one_more_key_leaves_the_first_as_it_was() {
    let tree = Tree::of(CONTEXT, 0..20u64);
    let more = tree.with(99);
    assert_eq!(tree, Tree::of(CONTEXT, 0..20u64));
    assert_eq!(more, Tree::of(CONTEXT, (0..20u64).chain([99])));
}

#[test]
fn a_prefix_keeps_its_bits_and_nothing_past_them() {
    let path = [0xffu8; 32];
    let p = Prefix::of(&path, 11).expect("within a path");
    assert_eq!(p.bytes(), &[0xff, 0xe0]);
    assert_eq!(Prefix::from_bytes(11, p.bytes()), Some(p));
    assert_eq!(
        Prefix::from_bytes(11, &[0xff, 0xf0]),
        None,
        "a bit past the prefix is set"
    );
    assert_eq!(Prefix::from_bytes(11, &[0xff]), None, "too few bytes");
    assert_eq!(Prefix::of(&path, PATH_BITS + 1), None);
    assert!(p.holds(&path));
    assert!(!p.holds(&[0; 32]));
    assert!(Prefix::ALL.holds(&[0; 32]));
    let low = p.half(0).expect("a bit left");
    let high = p.half(1).expect("a bit left");
    assert_eq!(low.bits(), 12);
    assert!(high.holds(&path) && !low.holds(&path));
    assert_eq!(Prefix::of(&path, PATH_BITS).and_then(|p| p.half(0)), None);
}

#[test]
fn a_copy_that_holds_the_set_fetches_nothing() {
    let tree = Tree::of(CONTEXT, 0..100u64);
    assert_eq!(Fetch::new(tree.digest(), &tree.clone()), None);
}

#[test]
fn a_few_keys_come_in_one_answer() {
    let other = Tree::of(CONTEXT, 0..6u64);
    let mut own = Tree::<u64>::new(CONTEXT);
    assert_eq!(fetch(&other, &mut own, 8), (1, 1));
    assert_eq!(own, other);
}

#[test]
fn an_answer_of_a_copy_that_changed_does_not_check() {
    let mut other = Tree::of(CONTEXT, 0..300u64);
    let own = Tree::of(CONTEXT, 0..290u64);
    let mut f = Fetch::new(other.digest(), &own).expect("the sets differ");
    let asks = f.asks();
    assert_eq!(asks, vec![Prefix::ALL]);
    other.insert(1000);
    assert_eq!(
        f.take(&own, Prefix::ALL, other.part(&Prefix::ALL, 8)),
        Err(Changed)
    );
}

#[test]
fn keys_outside_the_range_asked_do_not_check() {
    let other = Tree::of(CONTEXT, 0..300u64);
    let own = Tree::of(CONTEXT, 0..299u64);
    let mut f = Fetch::new(other.digest(), &own).expect("the sets differ");
    f.asks();
    let Part::Split { common, .. } = other.part(&Prefix::ALL, 8) else {
        panic!("300 keys are many");
    };
    assert_eq!(
        f.take(&own, Prefix::ALL, other.part(&Prefix::ALL, 8)),
        Ok(Vec::new())
    );
    let due = (0..2)
        .map(|side| common.half(side).expect("a bit left"))
        .find(|h| own.digest_of(h) != other.digest_of(h))
        .expect("the key own lacks is in one half");
    let wrong = (0..2)
        .map(|side| common.half(side).expect("a bit left"))
        .find(|h| *h != due)
        .expect("two halves");
    // The keys of the other half, given for this one.
    let Part::Keys(keys) = other.part(&wrong, usize::MAX) else {
        panic!("every key fits");
    };
    assert_eq!(f.take(&own, due, Part::Keys(keys)), Err(Changed));
}

#[test]
fn an_answer_about_a_range_not_due_changes_nothing() {
    let other = Tree::of(CONTEXT, 0..30u64);
    let own = Tree::<u64>::new(CONTEXT);
    let mut f = Fetch::new(other.digest(), &own).expect("the sets differ");
    let elsewhere = Prefix::ALL.half(1).expect("a bit left");
    assert_eq!(f.take(&own, elsewhere, Part::Keys(vec![1])), Ok(Vec::new()));
    assert!(!f.is_done());
}

#[test]
fn asked_again_a_fetch_names_every_range_it_still_needs() {
    let other = Tree::of(CONTEXT, 0..300u64);
    let own = Tree::<u64>::new(CONTEXT);
    let mut f = Fetch::new(other.digest(), &own).expect("the sets differ");
    assert_eq!(f.asks().len(), 1);
    assert!(f.asks().is_empty(), "each range is asked about once");
    f.again();
    assert_eq!(f.asks(), vec![Prefix::ALL]);
}

/// One key differs among `n`: a fetch asks about one range an exchange,
/// as many exchanges as the tree is deep.
#[test]
fn one_difference_costs_one_range_each_exchange() {
    for n in [10u64, 100, 1000, 3000] {
        let other = Tree::of(CONTEXT, 0..n);
        let mut own = Tree::of(CONTEXT, 0..n - 1);
        let (exchanges, ranges) = fetch(&other, &mut own, 8);
        assert_eq!(own, other);
        let depth = (64 - n.leading_zeros()) as usize + 4;
        assert!(exchanges <= depth, "{n} keys: {exchanges} exchanges");
        assert!(ranges <= 2 * depth, "{n} keys: {ranges} ranges");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// After any inserts and removes, the tree holds what a sorted set
    /// does, and equals the tree built of that set.
    #[test]
    fn the_tree_is_a_set(changes in prop::collection::vec((any::<bool>(), 0u64..300), 0..600)) {
        let mut tree = Tree::<u64>::new(CONTEXT);
        let mut plain = BTreeSet::new();
        for (add, key) in changes {
            if add {
                prop_assert_eq!(tree.insert(key), plain.insert(key));
            } else {
                prop_assert_eq!(tree.remove(&key), plain.remove(&key));
            }
        }
        prop_assert_eq!(tree.len(), plain.len());
        let mut keys = tree.keys();
        keys.sort_unstable();
        prop_assert_eq!(keys, plain.iter().copied().collect::<Vec<_>>());
        prop_assert_eq!(&tree, &Tree::of(CONTEXT, plain.iter().copied()));
        for key in 0..300u64 {
            prop_assert_eq!(tree.contains(&key), plain.contains(&key));
        }
    }

    /// A fetch leaves the copy with every key of the other set, and asks
    /// about ranges in proportion to the keys it lacked and had in excess.
    #[test]
    fn a_fetch_learns_every_key_it_lacks(
        theirs in prop::collection::btree_set(0u64..2000, 0..400),
        ours in prop::collection::btree_set(0u64..2000, 0..400),
        few in 1usize..10,
    ) {
        let other = Tree::of(CONTEXT, theirs.iter().copied());
        let mut own = Tree::of(CONTEXT, ours.iter().copied());
        let (_, ranges) = fetch(&other, &mut own, few);
        for key in &theirs {
            prop_assert!(own.contains(key));
        }
        let lacked = theirs.difference(&ours).count();
        let excess = ours.difference(&theirs).count();
        // Each key that differs leads down one path of about log n
        // ranges, two to a node.
        let bound = 2 * (lacked + excess + 1) * 16;
        prop_assert!(ranges <= bound, "{} ranges for {} lacked and {} in excess", ranges, lacked, excess);
    }

    /// The digest of a range is that of the tree of its keys.
    #[test]
    fn a_range_has_the_digest_of_its_keys(
        keys in prop::collection::btree_set(0u64..5000, 0..300),
        bits in 0u16..12,
        seed in any::<[u8; 32]>(),
    ) {
        let tree = Tree::of(CONTEXT, keys.iter().copied());
        let range = Prefix::of(&seed, bits).expect("within a path");
        let within: Vec<u64> = keys.iter().copied().filter(|k| range.holds(&tree.path(k))).collect();
        prop_assert_eq!(tree.digest_of(&range), Tree::of(CONTEXT, within.iter().copied()).digest());
        if let Part::Keys(mut named) = tree.part(&range, usize::MAX) {
            named.sort_unstable();
            prop_assert_eq!(named, within);
        }
    }
}

/// A copy of a tree shares every node with it, and once the tree changes,
/// the copy holds only the nodes that each change rebuilt: about `log₂ n`
/// for each, never a copy of the set.
#[test]
fn a_kept_copy_costs_the_nodes_that_changes_rebuilt() {
    let mut tree = Tree::of(CONTEXT, 0..1_000u64);
    let kept = tree.clone();
    assert_eq!(Tree::nodes_beside([&kept], &tree), 0);
    tree.insert(1_000);
    let one = Tree::nodes_beside([&kept], &tree);
    assert!((1..=30).contains(&one), "{one} nodes for one change");
    for key in 1_001..1_010u64 {
        tree.insert(key);
    }
    tree.remove(&3);
    let ten = Tree::nodes_beside([&kept], &tree);
    assert!(ten <= 10 * 30, "{ten} nodes for ten changes");
    // Two copies kept at once count the nodes they share once.
    assert_eq!(Tree::nodes_beside([&kept, &kept.clone()], &tree), ten);
}
