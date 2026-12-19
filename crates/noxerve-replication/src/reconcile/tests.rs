//! The tree against an ordered map, unions of ranges against sets, and the
//! steps of an exchange that the laws do not single out.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use proptest::prelude::*;

use super::*;

/// The larger version wins; a dead one stays out of digests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Write {
    version: u64,
    weight: u64,
    dead: bool,
}

impl Item<u64> for Write {
    fn join(&mut self, other: &Self) -> bool {
        let newer = other.version > self.version;
        if newer {
            *self = other.clone();
        }
        newer
    }

    fn hash128(&self, name: &u64) -> u128 {
        let h = blake3::hash(format!("{name} {self:?}").as_bytes());
        u128::from_be_bytes(h.as_bytes()[..16].try_into().unwrap())
    }

    fn weight(&self, _: &u64) -> u64 {
        self.weight
    }

    fn counts(&self) -> bool {
        !self.dead
    }
}

fn write(version: u64) -> Write {
    Write {
        version,
        weight: 10 + version % 7,
        dead: version % 5 == 4,
    }
}

fn digest_of<'a>(items: impl Iterator<Item = (&'a u64, &'a Write)>) -> Digest {
    items
        .filter(|(_, i)| i.counts())
        .fold(Digest::default(), |d, (n, i)| d.plus(Digest::of(n, i)))
}

fn range(a: u64, b: u64) -> Range<u64> {
    Range::new((a > 0).then_some(a), (b < 600).then_some(b))
}

#[derive(Clone, Debug)]
enum Change {
    Join(u64, u64),
    Forget(u64),
    /// Forgets every name from the first up to the second.
    Clear(u64, u64),
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        8 => (0u64..600, 0u64..40).prop_map(|(n, v)| Change::Join(n, v)),
        2 => (0u64..600).prop_map(Change::Forget),
        1 => (0u64..600, 1u64..200).prop_map(|(a, n)| Change::Clear(a, a + n)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// After any changes, the tree holds what an ordered map does, and its
    /// digests, sizes and cuts of any range are those counted item by item.
    #[test]
    fn content_is_an_ordered_map_with_sums(
        changes in prop::collection::vec(change(), 0..1500),
        ranges in prop::collection::vec((0u64..600, 0u64..=600, 1usize..40), 8),
    ) {
        let mut tree = Content::new();
        let mut plain: BTreeMap<u64, Write> = BTreeMap::new();
        for c in changes {
            match c {
                Change::Join(n, v) => {
                    let newer = plain.get(&n).is_none_or(|w| v > w.version);
                    if newer {
                        plain.insert(n, write(v));
                    }
                    prop_assert_eq!(tree.join(&n, &write(v)), newer);
                }
                Change::Forget(n) => prop_assert_eq!(tree.forget(&n), plain.remove(&n)),
                Change::Clear(a, b) => {
                    for n in a..b {
                        prop_assert_eq!(tree.forget(&n), plain.remove(&n));
                    }
                }
            }
        }
        prop_assert!(tree.iter(&Range::all()).eq(plain.iter()));
        prop_assert_eq!(tree.len(), plain.len() as u64);
        for n in 0..600 {
            prop_assert_eq!(tree.get(&n), plain.get(&n));
        }
        for (a, b, parts) in ranges {
            let r = range(a, b);
            let inside = || plain.iter().filter(|(n, _)| r.contains(n));
            prop_assert!(tree.iter(&r).eq(inside()));
            prop_assert_eq!(tree.digest(&r), digest_of(inside()));
            let weight = inside().map(|(_, i)| i.weight).sum::<u64>();
            prop_assert_eq!(tree.size(&r), (inside().count() as u64, weight));
            let cut = tree.cut(&r, parts);
            prop_assert!(cut.len() <= parts);
            prop_assert_eq!(&cut[0].0.from, &r.from);
            prop_assert_eq!(&cut[cut.len() - 1].0.to, &r.to);
            let most = inside().count().div_ceil(parts).max(1) as u64;
            for (i, (part, digest)) in cut.iter().enumerate() {
                prop_assert_eq!(tree.digest(part), *digest);
                prop_assert!(tree.size(part).0 <= most);
                if let Some((next, _)) = cut.get(i + 1) {
                    prop_assert_eq!(&part.to, &next.from);
                    prop_assert_eq!(tree.size(part).0, most);
                }
            }
        }
    }

    /// Unions of ranges are the sets of their names, in one form for each.
    #[test]
    fn ranges_are_sets(
        // No range ends at 0: whether names lie below a bound, no range knows.
        steps in prop::collection::vec((any::<bool>(), 0u64..20, 1u64..=20), 0..12),
        probe in (0u64..20, 1u64..=20),
    ) {
        let r = |a: u64, b: u64| Range::new((a > 0).then_some(a), (b < 20).then_some(b));
        let names = |x: &Range<u64>| -> BTreeSet<u64> { (0..20).filter(|n| x.contains(n)).collect() };
        let mut ranges = Ranges::none();
        let mut set = BTreeSet::new();
        for (add, a, b) in steps {
            let x = r(a, b);
            if add {
                let before = set.len();
                set.extend(names(&x));
                prop_assert_eq!(ranges.insert(x), set.len() > before);
            } else {
                ranges.remove(&x);
                set.retain(|n| !x.contains(n));
            }
        }
        let held: Vec<BTreeSet<u64>> = ranges.iter().map(names).collect();
        prop_assert_eq!(held.iter().flatten().copied().collect::<BTreeSet<_>>(), set.clone());
        for pair in held.windows(2) {
            prop_assert!(pair[0].last().unwrap() + 1 < *pair[1].first().unwrap(), "a gap");
        }
        prop_assert_eq!(ranges.is_all(), set.len() == 20);
        let probe = r(probe.0, probe.1);
        let of = names(&probe);
        prop_assert_eq!(ranges.covers(&probe), of.is_subset(&set));
        let all = |x: Vec<Range<u64>>| x.iter().flat_map(names).collect::<BTreeSet<_>>();
        prop_assert_eq!(all(ranges.within(&probe)), &of & &set);
        prop_assert_eq!(all(ranges.missing(&probe)), &of - &set);
    }
}

type Copy = Reconciler<u64, Write>;

fn step(copy: &mut Copy, input: Input<u64, Write>) -> Vec<Output<u64, Write>> {
    let mut out = Vec::new();
    copy.step(input, &mut out);
    out
}

/// Two copies that are equal send one digest, and nothing else.
#[test]
fn equal_copies_send_one_digest() {
    let (mut a, mut b) = (
        Copy::founded(Limits::default()),
        Copy::founded(Limits::default()),
    );
    for n in 0..1000 {
        step(&mut a, Input::Join(n, write(1)));
        step(&mut b, Input::Join(999 - n, write(1)));
    }
    let compare = Input::Compare {
        with: 2,
        range: Range::all(),
        differs: false,
    };
    let out = step(&mut a, compare);
    let [Output::Send(2, message)] = out.as_slice() else {
        panic!("{out:?}");
    };
    assert!(message.weight() <= 32, "{}", message.weight());
    assert_eq!(step(&mut b, Input::Received(1, message.clone())), []);
    assert!(a.is_idle() && b.is_idle());
}

/// A copy keeps a bounded number of ranges for each asker, and answers all
/// of them once it covers them.
#[test]
fn kept_questions_are_bounded() {
    let limits = Limits::default();
    let mut source = Copy::joining(limits);
    let ask = |n: u64| Ask {
        range: Range::one(2 * n),
        claim: Claim::Items(vec![]),
        cover: true,
    };
    for round in 0..40 {
        let asks = (0..10).map(|i| ask(round * 10 + i)).collect();
        let out = step(&mut source, Input::Received(7, Message::Question(asks)));
        let [Output::Send(7, Message::Answer(replies))] = out.as_slice() else {
            panic!("{out:?}");
        };
        assert!(replies.iter().all(|r| r.body == Body::Later));
        assert!(source.kept() <= limits.kept, "{}", source.kept());
    }
    step(&mut source, Input::CatchUp(vec![1]));
    let whole = Message::Answer(vec![Reply {
        range: Range::all(),
        body: Body::Lacks((0..800).map(|n| (n, write(1))).collect()),
        covers: Cover::Yes,
    }]);
    let out = step(&mut source, Input::Received(1, whole));
    assert!(out.contains(&Output::Whole));
    let mut told = Ranges::none();
    for o in out {
        if let Output::Send(7, Message::Answer(replies)) = o {
            for r in replies {
                assert_eq!(r.covers, Cover::Yes);
                told.insert(r.range);
            }
        }
    }
    assert!((0..400).all(|n| told.covers(&Range::one(2 * n))));
    assert_eq!(source.kept(), 0);
}

/// A wait ends when its name is covered, and fails when the worker is
/// degraded or stops.
#[test]
fn waits_end_by_events() {
    let mut new = Copy::joining(Limits::default());
    assert_eq!(step(&mut new, Input::Need(1, Range::one(5))), []);
    let out = step(&mut new, Input::CatchUp(vec![9]));
    let [Output::Send(9, Message::Question(asks))] = out.as_slice() else {
        panic!("{out:?}");
    };
    assert_eq!(
        asks[0].range,
        Range::one(5),
        "the name that is waited for goes first"
    );
    let one = Message::Answer(vec![Reply {
        range: Range::one(5),
        body: Body::Lacks(vec![(5, write(3))]),
        covers: Cover::Yes,
    }]);
    let out = step(&mut new, Input::Received(9, one));
    assert!(out.contains(&Output::Covered(1)), "{out:?}");
    assert!(!out.contains(&Output::Whole));
    assert_eq!(
        step(&mut new, Input::Need(2, Range::one(5))),
        [Output::Covered(2)]
    );

    step(&mut new, Input::Need(3, Range::one(6)));
    assert!(step(&mut new, Input::Degraded(true)).contains(&Output::Unavailable(3)));
    assert_eq!(
        step(&mut new, Input::Need(4, Range::one(5))),
        [Output::Unavailable(4)]
    );
    step(&mut new, Input::Degraded(false));
    step(&mut new, Input::Need(5, Range::one(6)));
    assert_eq!(step(&mut new, Input::Stop), [Output::Unavailable(5)]);
    assert_eq!(
        step(&mut new, Input::Need(6, Range::one(5))),
        [Output::Unavailable(6)]
    );
}

/// Once no listed member is left, the copy takes what every member of the
/// view holds, says what may be missing, once, and is whole.
#[test]
fn a_copy_whose_sources_are_gone_says_what_it_may_lack() {
    let mut new = Copy::joining(Limits::default());
    for w in [1, 2, 3] {
        step(&mut new, Input::Entered(w));
    }
    step(&mut new, Input::CatchUp(vec![1, 2]));
    step(&mut new, Input::Need(1, Range::one(5)));
    assert!(
        step(&mut new, Input::Left(1))
            .iter()
            .all(|o| !matches!(o, Output::MayLack(_)))
    );
    let out = step(&mut new, Input::Left(2));
    let [Output::Send(3, Message::Question(asks))] = out.as_slice() else {
        panic!("{out:?}");
    };
    assert!(
        asks.iter().all(|a| !a.cover),
        "answered at once, covered or not"
    );
    let held = Message::Answer(vec![Reply {
        range: Range::all(),
        body: Body::Lacks(vec![(5, write(3))]),
        covers: Cover::No,
    }]);
    let out = step(&mut new, Input::Received(3, held));
    let told: Vec<_> = out
        .iter()
        .filter(|o| !matches!(o, Output::Changed(_)))
        .collect();
    let may_lack = Output::MayLack(Cause::Gone(vec![1, 2]));
    assert_eq!(told, [&may_lack, &Output::Whole, &Output::Covered(1)]);
}

/// A copy that takes names from one that may lack items says so as well,
/// until it takes them from one that lacks nothing.
#[test]
fn a_doubt_travels_with_the_names() {
    let reply = |covers| {
        Message::Answer(vec![Reply {
            range: Range::all(),
            body: Body::Lacks(vec![]),
            covers,
        }])
    };
    let mut new = Copy::joining(Limits::default());
    step(&mut new, Input::CatchUp(vec![4]));
    let out = step(&mut new, Input::Received(4, reply(Cover::MayLack)));
    assert_eq!(out, [Output::MayLack(Cause::Source(4)), Output::Whole]);
    assert_eq!(new.covers(&Range::one(5)), Cover::MayLack);
    let out = step(&mut new, Input::Received(1, reply(Cover::Yes)));
    assert_eq!(out, [Output::LacksNothing]);
    assert_eq!(new.covers(&Range::one(5)), Cover::Yes);
    step(&mut new, Input::Received(4, reply(Cover::MayLack)));
    assert_eq!(new.covers(&Range::one(5)), Cover::Yes);
}

/// A source that kept a question forgets it as the link closes. The range
/// was asked of another source meanwhile; once that one is gone too, the
/// first is asked again.
#[test]
fn a_question_kept_before_a_link_closed_is_asked_again() {
    let mut new = Copy::joining(Limits::default());
    step(&mut new, Input::CatchUp(vec![4, 1]));
    let later = Message::Answer(vec![Reply {
        range: Range::all(),
        body: Body::Later,
        covers: Cover::No,
    }]);
    let asks = |out: &[Output<u64, Write>], of| {
        out.iter()
            .any(|o| matches!(o, Output::Send(to, Message::Question(_)) if *to == of))
    };
    assert!(asks(&step(&mut new, Input::Received(4, later)), 1));
    step(&mut new, Input::Closed(4));
    step(&mut new, Input::Round);
    assert!(asks(&step(&mut new, Input::Left(1)), 4));
}

/// Two equal copies end a doubt whichever of them compares, and say no more
/// than before once it ended, or while both have it.
#[test]
fn equal_copies_end_a_doubt_with_one_message_more() {
    let doubtful = || {
        let mut copy = Copy::joining(Limits::default());
        let out = step(&mut copy, Input::CatchUp(vec![]));
        let gone = Output::MayLack(Cause::Gone(vec![]));
        assert_eq!(out, [gone, Output::Whole]);
        copy
    };
    let compare = |a: &mut Copy, b: &mut Copy| {
        let start = Input::Compare {
            with: 2,
            range: Range::all(),
            differs: false,
        };
        let Some(Output::Send(2, message)) = step(a, start).pop() else {
            panic!("it compares");
        };
        step(b, Input::Received(1, message))
    };
    let mut sure = Copy::founded(Limits::default());
    let (mut a, mut b) = (doubtful(), doubtful());
    assert_eq!(compare(&mut a, &mut b), []);
    assert_eq!(compare(&mut sure, &mut b), [Output::LacksNothing]);
    let answer = compare(&mut a, &mut b);
    let [Output::Send(1, message)] = answer.as_slice() else {
        panic!("{answer:?}");
    };
    let out = step(&mut a, Input::Received(2, message.clone()));
    assert_eq!(out, [Output::LacksNothing]);
    assert_eq!(compare(&mut a, &mut b), []);
}

/// What the tree adds to each item is its hash and its weight, and 1/16 of
/// a child at most.
#[test]
fn the_tree_adds_little_to_an_item() {
    assert_eq!(Content::<Vec<u8>, Write>::ADDED, 24);
    const { assert!(Content::<Vec<u8>, Write>::CHILD <= 128) };
}
