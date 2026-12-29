//! The laws of `reconcile`, one property test for each, over the real
//! trees and state machines, with few names and small pieces so that cuts,
//! ties and full messages are frequent.

use std::collections::BTreeMap;

use noxerve_machine::{Machine, law};
use noxerve_placement::balance::Rng;
use noxerve_replication::reconcile::{
    Ask, Body, Claim, Content, Cover, Digest, Input, Limits, Message, Output, Range, Ranges,
    Reconciler, Reply,
};
use proptest::prelude::*;

use crate::reconcile_net::{Copy, Long, Net, Plant, Write};

const NAMES: u64 = 60;

type Items = BTreeMap<u64, Write>;

fn write() -> impl Strategy<Value = Write> {
    (0u64..4, 1u64..12).prop_map(|(version, weight)| Write { version, weight })
}

fn items(most: usize) -> impl Strategy<Value = Items> {
    prop::collection::btree_map(0..NAMES, write(), 0..most)
}

/// Two contents that share most items.
fn pair() -> impl Strategy<Value = (Items, Items)> {
    (items(50), items(8), items(8)).prop_map(|(base, a, b)| {
        let with = |x: Items| base.clone().into_iter().chain(x).collect();
        (with(a), with(b))
    })
}

/// Items that weigh more than their ranks.
fn heavy(most: usize) -> impl Strategy<Value = Items> {
    let write = (0u64..4, 40u64..120).prop_map(|(version, weight)| Write { version, weight });
    prop::collection::btree_map(0..NAMES, write, 0..most)
}

/// Two contents that share most items, of items that weigh more than their
/// ranks.
fn heavy_pair() -> impl Strategy<Value = (Items, Items)> {
    (heavy(20), heavy(20), heavy(20)).prop_map(|(base, a, b)| {
        let with = |x: Items| base.clone().into_iter().chain(x).collect();
        (with(a), with(b))
    })
}

/// Two whole copies compare until they hold the same. Returns whether they
/// do, and how many items crossed toward a copy that held them already.
fn compared_whole((x, y): &(Items, Items), limits: Limits, seed: u64, plant: Plant) -> (bool, u64) {
    let mut rng = Rng::new(seed);
    let mut net = Net::default();
    net.plant = plant;
    net.found(1, limits, x);
    net.found(2, limits, y);
    for _ in 0..20 {
        if net.items(1) == net.items(2) {
            break;
        }
        net.compare(1, 2, true);
        net.run(&mut rng);
    }
    (net.items(1) == net.items(2), net.sent.in_vain)
}

fn limits() -> impl Strategy<Value = Limits> {
    (2usize..5, 0u64..30, 60u64..200, 1usize..4).prop_map(|(parts, eager, piece, sources)| Limits {
        parts,
        eager,
        piece,
        sources,
        kept: 2,
    })
}

fn content(items: &Items) -> Content<u64, Write> {
    items.iter().map(|(n, i)| (*n, i.clone())).collect()
}

fn join(a: &Items, b: &Items) -> Items {
    let mut j = content(a);
    j.extend(b.clone());
    let all = j.iter(&Range::all()).map(|(n, i)| (*n, i.clone()));
    all.collect()
}

/// The ranges between these names: a partition of all names.
fn partition(mut cuts: Vec<u64>) -> Vec<Range<u64>> {
    cuts.sort_unstable();
    cuts.dedup();
    let from = std::iter::once(None).chain(cuts.iter().copied().map(Some));
    let to = cuts.iter().copied().map(Some).chain([None]);
    from.zip(to).map(|(a, b)| Range::new(a, b)).collect()
}

fn shuffle<T>(rng: &mut Rng, x: &mut [T]) {
    for i in (1..x.len()).rev() {
        x.swap(i, rng.index(i + 1));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(crate::CASES))]

    /// A digest adds: over any partition, the digests of the parts sum to
    /// the digest of the whole, and the empty range has the identity.
    #[test]
    fn digests_add_over_disjoint_ranges(
        x in items(60),
        cuts in prop::collection::vec(0..NAMES, 0..6),
    ) {
        let x = content(&x);
        let sum = partition(cuts)
            .iter()
            .fold(Digest::default(), |d, r| d.plus(x.digest(r)));
        prop_assert_eq!(sum, x.digest(&Range::all()));
        prop_assert_eq!(x.digest(&Range::new(Some(7), Some(7))), Digest::default());
    }

    /// Equal digests mean equal items: over every range, two contents have
    /// one digest exactly when they hold the same there, whatever the order
    /// the items came in.
    #[test]
    fn equal_digests_mean_equal_items((x, y) in pair(), a in 0..NAMES, b in 0..NAMES, seed: u64) {
        let mut late: Vec<_> = y.clone().into_iter().collect();
        shuffle(&mut Rng::new(seed), &mut late);
        let (cx, cy) = (content(&x), late.into_iter().collect::<Content<_, _>>());
        for r in [Range::new(Some(a), Some(b)), Range::new(None, Some(a)), Range::all()] {
            let same = cx.iter(&r).eq(cy.iter(&r));
            prop_assert_eq!(cx.digest(&r) == cy.digest(&r), same);
        }
    }

    /// Pieces merge: those of any cover of all names join to the content,
    /// in any order and any number of times.
    #[test]
    fn pieces_join_in_any_order_and_number(
        x in items(60),
        cuts in prop::collection::vec(0..NAMES, 0..6),
        more in prop::collection::vec((0..NAMES, 0..NAMES), 0..4),
        seed: u64,
    ) {
        let whole = content(&x);
        let mut pieces = partition(cuts);
        pieces.extend(pieces.clone());
        pieces.extend(more.into_iter().map(|(a, b)| Range::new(Some(a), Some(b))));
        shuffle(&mut Rng::new(seed), &mut pieces);
        let mut joined = Content::new();
        for r in &pieces {
            joined.extend(whole.iter(r).map(|(n, i)| (*n, i.clone())));
        }
        prop_assert!(joined == whole);
    }

}

proptest! {
    // Each case runs whole exchanges.
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Every item crosses at most once, toward the copy that lacks it: two
    /// copies whose items form a chain, and weigh more than their ranks,
    /// come to hold the same, and no item reaches a copy that held it, or
    /// more, already.
    #[test]
    fn between_chains_an_item_crosses_only_toward_a_copy_that_lacks_it(
        pair in heavy_pair(),
        parts in 2usize..5,
        eager in 0u64..400,
        piece in 300u64..900,
        seed: u64,
    ) {
        let limits = Limits { parts, eager, piece, ..Limits::default() };
        let (same, in_vain) = compared_whole(&pair, limits, seed, Plant::None);
        prop_assert!(same);
        prop_assert_eq!(in_vain, 0);
    }

    /// Covered: at every step of a catch-up from several sources, one of
    /// which crashes and one of whose links closes, a worker holds at least
    /// what the group held in each range it covers; it ends whole, having
    /// lacked nothing. The workers that join hold items from deltas before
    /// they cover anything. A guard: its sources hold the same, so it can't
    /// see a question by name asked of another source, which
    /// `a_range_covered_without_a_doubt_lacks_nothing` finds.
    #[test]
    fn a_covered_range_lacks_nothing(
        x in items(60),
        limits in limits(),
        late in items(6),
        early in items(8),
        seed: u64,
    ) {
        let mut rng = Rng::new(seed);
        let mut net = Net::default();
        for id in [1, 2, 3] {
            net.found(id, limits, &x);
        }
        // Worker 5 was admitted after 4 and names it as a source, which
        // answers it as far as it covers the names itself.
        for id in [4, 5] {
            net.add(id, Copy::joining(limits));
            for (n, i) in &early {
                net.step(id, Input::Join(*n, i.clone()));
            }
        }
        net.step(5, Input::CatchUp(vec![4, 2, 1]));
        net.step(4, Input::CatchUp(vec![2, 3, 1]));
        let (crash, close) = (rng.index(12), rng.index(12));
        let mut late = late.into_iter();
        for at in 0.. {
            if at == crash {
                net.crash(2);
            }
            if at == close {
                net.close(5, 1);
                net.step(5, Input::Opened(1));
                net.step(1, Input::Opened(5));
            }
            // The sources are written to meanwhile.
            if let Some((n, i)) = late.next() {
                net.step(3, Input::Join(n, i));
            }
            let more = net.deliver(&mut rng);
            for id in [4, 5] {
                let held = content(&net.items(id));
                for r in net.copies[&id].covered().iter() {
                    for (n, i) in x.iter().filter(|(n, _)| r.contains(n)) {
                        let has = held.get(n).is_some_and(|h| h.version >= i.version);
                        prop_assert!(has, "worker {id} covers {n} and lacks {i:?}");
                    }
                }
            }
            if !more && at > crash.max(close) {
                break;
            }
        }
        for id in [4, 5] {
            prop_assert!(net.copies[&id].is_whole(), "worker {id}: {:?}", net.copies[&id]);
            prop_assert_eq!(net.copies[&id].covered(), &Ranges::all());
            let told: Vec<_> = net.told.iter().filter(|(w, _)| *w == id).collect();
            prop_assert_eq!(told.iter().filter(|(_, o)| *o == Output::Whole).count(), 1);
            let lacks = told.iter().any(|(_, o)| matches!(o, Output::MayLack(_)));
            prop_assert!(!lacks);
        }
    }

    /// Sure: a worker that holds items from deltas takes the content from a
    /// copy in doubt, which holds a part of it, and from a sure one, and one
    /// of its links closes. Items weigh more than their ranks, so that the
    /// sources answer by rank. At every step, in each range that it covers and
    /// is not in doubt of, it holds at least what the sure copy held.
    #[test]
    fn a_range_covered_without_a_doubt_lacks_nothing(
        x in heavy(30),
        early in heavy(8),
        limits in limits(),
        seed: u64,
    ) {
        let mut rng = Rng::new(seed);
        let mut net = Net::default();
        net.found(1, limits, &x);
        // Worker 2 lost its source before it took anything, and holds what
        // deltas brought it.
        let mut doubting = Copy::joining(limits);
        doubting.step(Input::CatchUp(vec![9]), &mut Vec::new());
        doubting.step(Input::Left(9), &mut Vec::new());
        net.add(2, doubting);
        for (n, i) in &x {
            if rng.index(2) == 0 {
                net.step(2, Input::Join(*n, Write { version: i.version.saturating_sub(1), ..*i }));
            }
        }
        net.add(4, Copy::joining(limits));
        for (n, i) in &early {
            net.step(4, Input::Join(*n, i.clone()));
        }
        net.step(4, Input::CatchUp(vec![2, 1]));
        let close = rng.index(12);
        for at in 0.. {
            if at == close {
                net.close(4, 2);
                net.step(4, Input::Opened(2));
                net.step(2, Input::Opened(4));
            }
            let more = net.deliver(&mut rng);
            let copy = &net.copies[&4];
            let held = content(&net.items(4));
            let doubt = |n: &u64| copy.doubtful().iter().any(|d| d.contains(n));
            for r in copy.covered().iter() {
                for (n, i) in x.iter().filter(|(n, _)| r.contains(n) && !doubt(n)) {
                    let has = held.get(n).is_some_and(|h| h.version >= i.version);
                    prop_assert!(has, "it is sure of {} and lacks {:?}", n, i);
                }
            }
            if !more && at > close {
                break;
            }
        }
        prop_assert!(net.copies[&4].is_whole());
    }

    /// A doubt ends: copies that joined after every member they could take
    /// the content from was lost tell so once, and go on telling it to those
    /// that join later; once the lost member is back, comparisons alone end
    /// the doubt in all of them, and each tells that once. The copies that
    /// join hold items from deltas before they cover anything, and take the
    /// rest from a copy in doubt.
    #[test]
    fn a_doubt_ends_with_a_copy_that_lacks_nothing(
        x in items(60),
        late in items(6),
        early in items(6),
        limits in limits(),
        joining in 1u64..5,
        taken in 0usize..8,
        returns: bool,
        differs: bool,
        seed: u64,
    ) {
        let mut rng = Rng::new(seed);
        let mut net = Net::default();
        net.found(1, limits, &x);
        let ids: Vec<u64> = (2..2 + joining).collect();
        for &id in &ids {
            net.add(id, Copy::joining(limits));
            for (n, i) in &early {
                net.step(id, Input::Join(*n, i.clone()));
            }
            if id == 2 {
                // The first loses its source with a part of the content.
                net.step(2, Input::Entered(1));
                net.step(2, Input::CatchUp(vec![1]));
                for _ in 0..taken {
                    net.deliver(&mut rng);
                }
                let lost = net.lose(1);
                net.run(&mut rng);
                net.away = Some(lost);
            } else {
                net.step(id, Input::CatchUp((2..id).collect()));
                net.run(&mut rng);
            }
        }
        for (n, i) in late {
            net.step(2, Input::Join(n, i));
        }
        let count = |net: &Net, id, what: fn(&Output<u64, Write>) -> bool| {
            net.told.iter().filter(|(w, o)| *w == id && what(o)).count()
        };
        let doubts = |net: &Net, id| count(net, id, |o| matches!(o, Output::MayLack(_)));
        let ends = |net: &Net, id| count(net, id, |o| *o == Output::LacksNothing);
        let doubted = doubts(&net, 2) == 1;
        if returns {
            let back = net.away.take().expect("the lost member");
            net.add(1, back);
        }
        // Every copy compares with every other, round by round.
        for _ in 0..=joining {
            for &a in net.ids().iter() {
                for &b in net.ids().iter().filter(|b| **b != a) {
                    net.compare(a, b, differs);
                    net.run(&mut rng);
                }
            }
        }
        for &id in &ids {
            let sure = net.copies[&id].covers(&Range::all()) == Cover::Yes;
            prop_assert_eq!(doubts(&net, id), usize::from(doubted), "worker {}", id);
            prop_assert_eq!(ends(&net, id), usize::from(doubted && returns), "worker {}", id);
            prop_assert_eq!(sure, returns || !doubted, "worker {}", id);
            if sure {
                let held = net.items(id);
                let lacks = |(n, i): (&u64, &Write)| {
                    held.get(n).is_none_or(|h| h.version < i.version)
                };
                prop_assert!(!x.iter().any(lacks));
            }
        }
    }

    /// A doubt ends name by name: of copies that are sure of some ranges
    /// each, all become sure of what any of them was sure of, by comparisons
    /// alone, also if a comparison can't name all the ranges in doubt. Then
    /// they send no more than copies without a doubt.
    #[test]
    fn a_doubt_ends_wherever_another_copy_is_sure(
        sure in prop::collection::vec(
            prop::collection::vec((0..NAMES, 1..NAMES / 4), 0..20), 2..5),
        limits in limits(),
        seed: u64,
    ) {
        let mut rng = Rng::new(seed);
        let mut net = Net::default();
        let mut any = Ranges::none();
        let mut most = 0;
        for (id, sure) in (1..).zip(&sure) {
            let mut copy = Copy::joining(limits);
            copy.step(Input::CatchUp(vec![9]), &mut Vec::new());
            for &(from, len) in sure {
                let range = Range::new(Some(from), Some(from + len));
                any.insert(range.clone());
                let reply = Reply { range, body: Body::Equal, covers: Cover::Yes };
                let answer = Message::Answer(vec![reply]);
                copy.step(Input::Received(9, answer), &mut Vec::new());
            }
            copy.step(Input::Left(9), &mut Vec::new());
            most = most.max(copy.doubtful().len());
            net.add(id, copy);
        }
        let ids = net.ids();
        // Each range in doubt is named once in so many comparisons with the
        // same copy, and a message may hold one answer only.
        let turns = most.div_ceil(limits.parts) * ids.len() * 21;
        for turn in 0..=turns {
            for &a in &ids {
                for &b in ids.iter().filter(|b| **b != a) {
                    net.compare(a, b, false);
                    net.run(&mut rng);
                }
            }
            let one = |c: &Copy| c.doubtful() == net.copies[&1].doubtful();
            if turn + 1 < turns && net.copies.values().all(one) {
                break;
            }
        }
        let rest = any.missing(&Range::all());
        for copy in net.copies.values() {
            prop_assert_eq!(copy.doubtful().iter().cloned().collect::<Vec<_>>(), rest.clone());
        }
        // Then each comparison is one digest and its answer.
        let before = net.sent.frames;
        for &a in &ids {
            for &b in ids.iter().filter(|b| **b != a) {
                net.compare(a, b, false);
            }
        }
        net.run(&mut rng);
        let pairs = (ids.len() * (ids.len() - 1)) as u64;
        prop_assert_eq!(net.sent.frames - before, 2 * pairs);
    }

    /// Both get the join: whoever compares, and also when both do at once.
    #[test]
    fn a_comparison_ends_with_the_join_in_both(
        (x, y) in pair(),
        limits in limits(),
        both: bool,
        differs: bool,
        seed: u64,
    ) {
        let mut net = Net::default();
        net.found(1, limits, &x);
        net.found(2, limits, &y);
        net.compare(1, 2, differs);
        if both {
            net.compare(2, 1, differs);
        }
        net.run(&mut Rng::new(seed));
        let j = join(&x, &y);
        prop_assert_eq!(net.items(1), j.clone());
        prop_assert_eq!(net.items(2), j);
        prop_assert!(net.copies.values().all(Copy::is_idle));
    }

    /// Bounded, where names make up most of a message: no message weighs
    /// more than a piece, and every doubt is named all the same, as many in
    /// one comparison as fit.
    #[test]
    fn messages_with_long_names_are_bounded(
        held in prop::collection::btree_set(0..NAMES, 0..40),
        sure in prop::collection::btree_set(0..NAMES / 2, 0..30),
        gives in prop::collection::btree_set(0..NAMES, 0..6),
        piece in 1000u64..2500,
    ) {
        let limits = Limits { eager: 40, piece, ..Limits::default() };
        let write = Write { version: 1, weight: 20 };
        let joins = |copy: &mut Reconciler<Long, Write>, names: &std::collections::BTreeSet<u64>| {
            for n in names {
                copy.step(Input::Join(Long(*n), write.clone()), &mut Vec::new());
            }
        };
        // One is sure of some single names between its doubts, and the
        // other of all.
        let mut a = Reconciler::joining(limits);
        a.step(Input::CatchUp(vec![9]), &mut Vec::new());
        let replies = sure.iter().map(|n| Reply {
            range: Range::one(Long(2 * n)),
            body: Body::Equal,
            covers: Cover::Yes,
        });
        a.step(Input::Received(9, Message::Answer(replies.collect())), &mut Vec::new());
        a.step(Input::Left(9), &mut Vec::new());
        a.step(Input::Entered(2), &mut Vec::new());
        let mut b = Reconciler::founded(limits);
        joins(&mut a, &held);
        joins(&mut b, &held);
        joins(&mut b, &gives);
        let doubts = a.doubtful().len();
        let mut turns = 0;
        while !a.doubtful().is_empty() {
            turns += 1;
            // A message names three ranges at least, and every comparison
            // ends the doubts that it names.
            prop_assert!(turns <= 2 + doubts.div_ceil(3), "{turns} for {doubts}");
            let start = Input::Compare { with: 2, range: Range::all(), differs: false };
            let mut steps = std::collections::VecDeque::from([(1, start)]);
            while let Some((id, input)) = steps.pop_front() {
                let mut out = Vec::new();
                if id == 1 { &mut a } else { &mut b }.step(input, &mut out);
                for o in out {
                    if let Output::Send(to, message) = o {
                        prop_assert!(message.weight() <= piece, "{} {message:?}", message.weight());
                        steps.push_back((to, Input::Received(id, message)));
                    }
                }
            }
        }
        prop_assert_eq!(a.content(), b.content());
    }

    /// Bounded: no message weighs more than a piece, and one difference is
    /// settled within ⌈log k⌉ + 1 questions, to the base of the parts. No
    /// item or range here weighs more than a piece by itself.
    #[test]
    fn messages_and_questions_are_bounded(
        k in 1u64..1000,
        at: prop::sample::Index,
        mine: bool,
        parts in 2usize..33,
        seed: u64,
    ) {
        let limits = Limits { parts, eager: 40, piece: 1400, ..Limits::default() };
        let x: Items = (0..k).map(|n| (3 * n, Write { version: 1, weight: 20 })).collect();
        let mut y = x.clone();
        y.remove(&(3 * at.index(k as usize) as u64));
        let mut net = Net::default();
        net.found(1, limits, if mine { &x } else { &y });
        net.found(2, limits, if mine { &y } else { &x });
        net.compare(1, 2, false);
        net.run(&mut Rng::new(seed));
        prop_assert_eq!(net.items(1), x.clone());
        prop_assert_eq!(net.items(2), x.clone());
        prop_assert!(net.sent.heaviest <= limits.piece, "{}", net.sent.heaviest);
        let mut levels = 0;
        let mut left = k;
        while left > 1 {
            left = left.div_ceil(parts as u64);
            levels += 1;
        }
        prop_assert!(net.sent.questions <= levels + 1, "{} for {k}", net.sent.questions);

        // A newcomer, who lacks everything.
        net.sent.heaviest = 0;
        net.add(3, Copy::joining(limits));
        net.step(3, Input::CatchUp(vec![2, 1]));
        net.run(&mut Rng::new(seed));
        prop_assert_eq!(net.items(3), x);
        prop_assert!(net.sent.heaviest <= limits.piece, "{}", net.sent.heaviest);
    }
}

fn range() -> impl Strategy<Value = Range<u64>> {
    let bound = || prop::option::of(0u64..12);
    (bound(), bound()).prop_map(|(a, b)| Range::new(a, b))
}

fn digest() -> impl Strategy<Value = Digest> {
    (0u64..3, 0u64..40, 0u128..3).prop_map(|(count, length, hash)| Digest {
        count,
        length,
        hash,
    })
}

fn held() -> impl Strategy<Value = Vec<(u64, Write)>> {
    prop::collection::vec((0u64..12, write()), 0..4)
}

fn ranks() -> impl Strategy<Value = Vec<(u64, u128)>> {
    prop::collection::vec((0u64..12, 0u128..8), 0..4)
}

fn message() -> impl Strategy<Value = Message<u64, Write>> {
    let claim = prop_oneof![
        digest().prop_map(Claim::Digest),
        held().prop_map(Claim::Items),
        ranks().prop_map(Claim::Ranks),
        prop::collection::vec((0u64..12, prop::option::of(0u128..8)), 0..4).prop_map(Claim::Named),
    ];
    let ask = (range(), claim, any::<bool>()).prop_map(|(range, claim, cover)| Ask {
        range,
        claim,
        cover,
    });
    let parts = prop::collection::vec((prop::option::of(0u64..12), digest()), 0..4);
    let body = prop_oneof![
        Just(Body::Equal),
        Just(Body::Later),
        held().prop_map(Body::Items),
        held().prop_map(Body::Lacks),
        ranks().prop_map(Body::Ranks),
        (held(), prop::collection::vec(0u64..12, 0..3), digest())
            .prop_map(|(h, w, d)| Body::Ranked(h, w, d)),
        parts.prop_map(Body::Parts),
    ];
    let covers = prop::sample::select(vec![Cover::No, Cover::MayLack, Cover::Yes]);
    let reply = (range(), body, covers).prop_map(|(range, body, covers)| Reply {
        range,
        body,
        covers,
    });
    prop_oneof![
        (range(), digest(), prop::collection::vec(range(), 0..3))
            .prop_map(|(r, d, unsure)| Message::Compare(r, d, unsure)),
        prop::collection::vec(ask, 0..3).prop_map(Message::Question),
        prop::collection::vec(reply, 0..3).prop_map(Message::Answer),
        (held(), prop::collection::vec((range(), digest()), 0..2))
            .prop_map(|(i, c)| Message::Give(i, c)),
    ]
}

fn input() -> impl Strategy<Value = Input<u64, Write>> {
    let w = || 1u64..5;
    prop_oneof![
        4 => (w(), message()).prop_map(|(w, m)| Input::Received(w, m)),
        2 => (0u64..12, write()).prop_map(|(n, i)| Input::Join(n, i)),
        1 => prop::collection::vec(w(), 0..3).prop_map(Input::CatchUp),
        1 => w().prop_map(Input::Entered),
        1 => w().prop_map(Input::Left),
        1 => w().prop_map(Input::Closed),
        1 => w().prop_map(Input::Opened),
        1 => (w(), range(), any::<bool>()).prop_map(|(with, range, differs)| Input::Compare {
            with,
            range,
            differs,
        }),
        1 => (0u64..9, range()).prop_map(|(id, r)| Input::Need(id, r)),
        1 => any::<bool>().prop_map(Input::Degraded),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(crate::CASES))]

    /// The laws of every state machine, under any messages at all, also
    /// ones no copy sends: none makes a copy panic, two copies given the
    /// same inputs give the same outputs, and the state is the whole state.
    #[test]
    fn a_reconciler_is_a_state_machine(
        inputs in prop::collection::vec(input(), 0..40),
        limits in limits(),
        founded: bool,
    ) {
        let build = || if founded { Copy::founded(limits) } else { Copy::joining(limits) };
        prop_assert_eq!(law::determinism(build, &inputs), Ok(()));
        prop_assert_eq!(law::whole_state(build(), &inputs), Ok(()));
    }
}

/// The law above finds a planted bug: answers that carry the items the
/// asker holds as well.
#[test]
fn sending_equal_items_breaks_the_law() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let found = (0..64).any(|seed| {
        let pair = heavy_pair()
            .new_tree(&mut runner)
            .expect("a pair")
            .current();
        let limits = Limits {
            eager: 400,
            ..Limits::default()
        };
        let (same, in_vain) = compared_whole(&pair, limits, seed, Plant::EqualItems);
        !same || in_vain > 0
    });
    assert!(found, "no case sent an equal item");
}

/// The case that `between_chains_an_item_crosses_only_toward_a_copy_that_lacks_it`
/// found once, shrunk (its seed is in `proptest-regressions/reconcile.txt`),
/// with 4 parts, ranks claimed up to 46 bytes, pieces of 354 bytes, and the
/// network's seed 0. Copy 1 asked about three ranges in one question, and
/// its piece held only the first part of what it gave. It asked about the
/// first range again, by itself, and told copy 2 to compare the span of the
/// other two, which held the first. Two exchanges then asked about names 3
/// to 23 at once, and item 3 crossed to copy 1 twice. A copy now gives what
/// does not fit once it asks again, so that exchange stays the only one,
/// and the item crosses once.
#[test]
fn what_a_gift_cannot_hold_crosses_once() {
    let w = |version, weight| Write { version, weight };
    let one = [
        (1, w(0, 46)),
        (2, w(0, 40)),
        (18, w(3, 62)),
        (19, w(0, 103)),
        (20, w(0, 74)),
        (21, w(0, 115)),
        (22, w(0, 83)),
        (23, w(0, 46)),
        (44, w(1, 46)),
    ];
    let two = [
        (0, w(0, 40)),
        (2, w(0, 40)),
        (3, w(0, 40)),
        (24, w(0, 40)),
        (45, w(0, 40)),
    ];
    let pair = (one.into_iter().collect(), two.into_iter().collect());
    let limits = Limits {
        parts: 4,
        eager: 46,
        piece: 354,
        ..Limits::default()
    };
    let (same, in_vain) = compared_whole(&pair, limits, 0, Plant::None);
    assert!(same);
    assert_eq!(in_vain, 0);
}
