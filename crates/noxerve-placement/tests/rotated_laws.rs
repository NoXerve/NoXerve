//! The laws of the trees that each message turns: everyone once, one copy
//! from the sender, one crossing per site, the same tree for the same view,
//! and an even load.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_placement::fanout::rotated::{BETWEEN, FIRST, INNER, RotatedTrees};
use noxerve_placement::{GroupSalt, View, WorkerId};
use proptest::prelude::*;

fn site(sites: u64, w: WorkerId) -> Option<String> {
    (sites > 1).then(|| format!("site-{}", w * 7 % sites))
}

fn trees(members: &BTreeSet<WorkerId>, sites: u64) -> RotatedTrees {
    let view = View::new(0, members.iter().copied());
    RotatedTrees::new(&GroupSalt::derive(b"laws"), &view, |w| site(sites, w))
}

/// The levels of a heap of `n` in which the first has `first` children and
/// each other one `inner`.
fn levels(n: usize, first: usize, inner: usize) -> usize {
    let (mut left, mut level, mut depth) = (n - 1, first, 0);
    while left > 0 {
        left = left.saturating_sub(level);
        level *= inner;
        depth += 1;
    }
    depth
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// The parent of a member is the one whose children it is among: every
    /// member but the sender has one, in the view, unless a sender outside
    /// the view sends to it.
    #[test]
    fn a_parent_is_the_member_that_sends_on(
        members in prop::collection::btree_set(0u64..2000, 2..60),
        sites in 1u64..6,
        sender in any::<prop::sample::Index>(),
        outside: bool,
        key: u64,
    ) {
        let trees = trees(&members, sites);
        let sender = if outside { 5000 } else {
            *members.iter().nth(sender.index(members.len())).unwrap()
        };
        for &m in &members {
            let parent = trees.parent(sender, key, m);
            if m == sender {
                prop_assert_eq!(parent, None);
            } else if outside && trees.children(sender, key, sender).contains(&m) {
                prop_assert_eq!(parent, None, "{} is sent to by the sender", m);
            } else {
                let p = parent.expect("a parent in the view");
                prop_assert!(members.contains(&p));
                prop_assert!(trees.children(sender, key, p).contains(&m));
            }
        }
        prop_assert_eq!(trees.parent(sender, key, 9999), None);
    }

    #[test]
    fn everyone_gets_it_once_over_few_links(
        members in prop::collection::btree_set(0u64..2000, 1..200),
        sites in 1u64..12,
        sender in any::<prop::sample::Index>(),
        outside: bool,
        key: u64,
    ) {
        let trees = trees(&members, sites);
        let sender = if outside { 5000 } else {
            *members.iter().nth(sender.index(members.len())).unwrap()
        };
        let mut depth = BTreeMap::from([(sender, 0)]);
        let mut crossings = BTreeMap::<_, usize>::new();
        let mut next = VecDeque::from([sender]);
        while let Some(w) = next.pop_front() {
            let children = trees.children(sender, key, w);
            let most = if w == sender { FIRST } else { INNER };
            prop_assert!(children.len() <= most, "{w} has {children:?}");
            for c in children {
                prop_assert!(members.contains(&c));
                prop_assert_eq!(depth.insert(c, depth[&w] + 1), None, "{} again", c);
                if !(outside && w == sender) && site(sites, c) != site(sites, w) {
                    *crossings.entry(site(sites, c)).or_default() += 1;
                }
                next.push_back(c);
            }
        }
        let mut all = members.clone();
        all.insert(sender);
        prop_assert_eq!(depth.keys().copied().collect::<BTreeSet<_>>(), all);
        prop_assert!(crossings.values().all(|c| *c == 1), "{crossings:?}");

        // The heads' tree, and below a head the tree of its site.
        let mut at = BTreeMap::<_, usize>::new();
        for &w in &members {
            *at.entry(site(sites, w)).or_default() += 1;
        }
        let largest = *at.values().max().unwrap();
        let bound = if at.len() == 1 {
            levels(members.len() + usize::from(outside), FIRST, INNER)
        } else {
            // From the sender to its site's head, then along the heads.
            let head = 1 + levels(at.len(), 1, BETWEEN) + levels(largest, INNER - BETWEEN, INNER);
            head.max(levels(largest + 1, 1, INNER))
        };
        let deepest = *depth.values().max().unwrap();
        prop_assert!(deepest <= bound, "{deepest} levels, {bound} at most");
    }

    /// The sender sends one copy, to the head of its site, or to another
    /// site's head if it is alone in its own.
    #[test]
    fn the_sender_sends_one_copy(
        members in prop::collection::btree_set(0u64..2000, 2..200),
        sites in 1u64..12,
        sender in any::<prop::sample::Index>(),
        key: u64,
    ) {
        let trees = trees(&members, sites);
        let sender = *members.iter().nth(sender.index(members.len())).unwrap();
        let children = trees.children(sender, key, sender);
        prop_assert_eq!(children.len(), FIRST);
        let alone = members.iter().all(|w| *w == sender || site(sites, *w) != site(sites, sender));
        prop_assert_eq!(site(sites, children[0]) == site(sites, sender), !alone);
    }

    /// A member outside the view sends nothing on, and nobody to it.
    #[test]
    fn a_stranger_has_no_children(key: u64, members in prop::collection::btree_set(0u64..99, 0..20)) {
        prop_assert_eq!(trees(&members, 3).children(1, key, 1000), Vec::<WorkerId>::new());
    }
}

/// The copies that each member sends, against the mean.
fn load(n: u64, sites: u64, sender: impl Fn(u64) -> WorkerId) -> (f64, f64, Vec<f64>) {
    let trees = trees(&(0..n).collect(), sites);
    let mut sent = vec![0usize; n as usize];
    let messages = 4000u64;
    for m in 0..messages {
        let key = m.wrapping_mul(0x1234_5678_9abc_def1);
        for w in 0..n {
            sent[w as usize] += trees.children(sender(m), key, w).len();
        }
    }
    let mean = (messages * (n - 1)) as f64 / n as f64;
    let load: Vec<f64> = sent.iter().map(|s| *s as f64 / mean).collect();
    let most = load.iter().copied().fold(0.0, f64::max);
    let least = load.iter().copied().fold(f64::MAX, f64::min);
    (least, most, load)
}

#[test]
fn the_load_is_even() {
    for (n, sites) in [(3, 1), (30, 1), (90, 1), (90, 3)] {
        let (least, most, _) = load(n, sites, |m| m % n);
        println!("{n} members, {sites} sites, all send: {least:.2} to {most:.2} times the mean");
        assert!(least > 0.8 && most < 1.2, "{least} to {most}");

        let (_, _, one) = load(n, sites, |_| 0);
        let others = one[1..].iter().copied().fold(0.0, f64::max);
        println!(
            "  one sends: {:.2} times the mean, others up to {others:.2}",
            one[0]
        );
        // It sends one copy, and the mean is a little below one.
        assert!(one[0] <= n as f64 / (n - 1) as f64 + 1e-9);
        assert!(others < 1.3, "{others}");
    }
}
