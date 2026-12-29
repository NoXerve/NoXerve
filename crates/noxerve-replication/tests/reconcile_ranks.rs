//! Questions that follow an answer by rank: a question by name goes only to
//! the copy that named the ranks, and covers no more than that answer did;
//! and items of equal rank that differ are sent all the same, on each path
//! where ranks are compared: an answer by rank to ranks, to names, or to a
//! digest, alone or beside items that differ in rank, whether the copies
//! are known to differ or not. And the checks that a gift after an answer by
//! rank carries, which the other copy compares apart where they differ.
mod reconcile_net;

use std::collections::VecDeque;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::reconcile::{
    Ask, Body, Claim, Cover, Digest, Input, Item, Limits, Message, Output, Range, Reconciler, Reply,
};
use proptest::prelude::*;
use reconcile_net::{Copy, Write};

fn w(version: u64) -> Write {
    Write {
        version,
        weight: 40,
    }
}

fn step(c: &mut Copy, i: Input<u64, Write>) -> Vec<Output<u64, Write>> {
    let mut out = Vec::new();
    c.step(i, &mut out);
    out
}

fn sends(out: &[Output<u64, Write>], to: WorkerId) -> Vec<Message<u64, Write>> {
    out.iter()
        .filter_map(|o| match o {
            Output::Send(t, m) if *t == to => Some(m.clone()),
            _ => None,
        })
        .collect()
}

/// Delivers every message between `copies`, whose ids are their places,
/// until none is under way, starting with `out` of copy `from`: at most
/// 10,000 frames, or it panics, as copies that never end would send for
/// ever.
fn settle<N: noxerve_replication::reconcile::Name, I: Item<N>>(
    copies: &mut [&mut Reconciler<N, I>],
    from: WorkerId,
    out: Vec<Output<N, I>>,
) -> usize {
    let mut queue: VecDeque<_> = out.into_iter().map(|o| (from, o)).collect();
    let mut frames = 0;
    while let Some((from, o)) = queue.pop_front() {
        if let Output::Send(to, m) = o {
            frames += 1;
            assert!(frames <= 10_000, "no end");
            let mut out = Vec::new();
            copies[to as usize].step(Input::Received(from, m), &mut out);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
    }
    frames
}

fn limits() -> Limits {
    Limits {
        parts: 2,
        eager: 30,
        piece: 1000,
        sources: 2,
        kept: 4,
    }
}

/// B is whole but in doubt of every name: its one source left. It holds
/// 1@1.
fn in_doubt() -> Copy {
    let mut b = Copy::joining(limits());
    step(&mut b, Input::CatchUp(vec![9]));
    step(&mut b, Input::Left(9));
    assert!(b.is_whole());
    assert_eq!(b.covers(&Range::all()), Cover::MayLack);
    step(&mut b, Input::Join(1, w(1)));
    b
}

/// C is sure, and holds 1@1 and 2@1.
fn sure() -> Copy {
    let mut c = Copy::founded(limits());
    step(&mut c, Input::Join(1, w(1)));
    step(&mut c, Input::Join(2, w(1)));
    c
}

/// A joins, and already holds 1@0, from a delta: it claims its digest, B
/// answers by rank, and A asks B for name 1 by name. Gives that question.
fn asks_by_name(a: &mut Copy, b: &mut Copy, sources: Vec<WorkerId>) -> Message<u64, Write> {
    let (ia, ib) = (0, 1);
    step(a, Input::Join(1, w(0)));
    let out = step(a, Input::CatchUp(sources));
    let question = sends(&out, ib).remove(0);
    let out = step(b, Input::Received(ia, question));
    let answer = sends(&out, ia).remove(0);
    let out = step(a, Input::Received(ib, answer));
    let question = sends(&out, ib).remove(0);
    let Message::Question(asks) = &question else {
        panic!("a question: {question:?}");
    };
    assert!(format!("{asks:?}").contains("Named"), "{asks:?}");
    question
}

/// The link to B closes with the question by name on it: C, a sure copy,
/// is asked about the whole range, not by those names alone.
#[test]
fn a_question_by_name_is_asked_only_of_the_copy_that_named_the_ranks() {
    let (mut a, mut b, mut c) = (Copy::joining(limits()), in_doubt(), sure());
    asks_by_name(&mut a, &mut b, vec![1, 2]);
    let out = step(&mut a, Input::Closed(1));
    let asked = sends(&out, 2);
    assert!(!format!("{asked:?}").contains("Named"), "{asked:?}");
    settle(&mut [&mut a, &mut b, &mut c], 0, out);
    let lacks = a.content().get(&2).is_none();
    assert!(
        !(a.covers(&Range::all()) == Cover::Yes && lacks),
        "A is sure of every name and lacks 2, which the sure copy C held"
    );
    assert!(a.is_whole());
}

/// B's doubt ends before it hears the question by name: its answer covers
/// no more than its answer by rank did, since A takes only what B held
/// then.
#[test]
fn an_answer_by_name_covers_no_more_than_the_answer_by_rank() {
    let (mut a, mut b, mut c) = (Copy::joining(limits()), in_doubt(), sure());
    let question = asks_by_name(&mut a, &mut b, vec![1]);
    let compare = Input::Compare {
        with: 2,
        range: Range::all(),
        differs: false,
    };
    step(&mut b, Input::Entered(2));
    let out = step(&mut b, compare);
    settle(&mut [&mut a, &mut b, &mut c], 1, out);
    assert_eq!(b.covers(&Range::all()), Cover::Yes, "B's doubt ended");
    let out = step(&mut b, Input::Received(0, question));
    settle(&mut [&mut a, &mut b, &mut c], 1, out);
    let lacks = a.content().get(&2).is_none();
    assert!(lacks, "only C and B hold 2");
    assert_eq!(a.covers(&Range::all()), Cover::MayLack);
}

/// Joins by (version, tag); ranks by version and a 2-bit fingerprint of the
/// tag, as member entries do with 62 bits: tags 1 and 5 have one rank.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Tagged {
    version: u64,
    tag: u64,
}

impl Item<u64> for Tagged {
    fn join(&mut self, o: &Self) -> bool {
        let key = |e: &Tagged| (e.version, e.tag % 4, e.tag);
        let newer = key(o) > key(self);
        if newer {
            *self = o.clone();
        }
        newer
    }

    fn hash128(&self, n: &u64) -> u128 {
        let h = blake3::hash(format!("{n} {} {}", self.version, self.tag).as_bytes());
        u128::from_be_bytes(h.as_bytes()[..16].try_into().unwrap())
    }

    fn weight(&self, _: &u64) -> u64 {
        80
    }

    const RANKED: bool = true;

    fn rank(&self) -> Option<u128> {
        Some(u128::from(self.version) << 64 | u128::from(self.tag % 4))
    }
}

type Tags = Reconciler<u64, Tagged>;

/// Compares `a` with `b` until they hold the same; gives the comparisons.
fn compare_until_equal(a: &mut Tags, b: &mut Tags, differs: bool, most: usize) -> usize {
    for round in 0..=most {
        if a.content().digest(&Range::all()) == b.content().digest(&Range::all()) {
            return round;
        }
        let mut out = Vec::new();
        let compare = Input::Compare {
            with: 1,
            range: Range::all(),
            differs,
        };
        a.step(Input::Entered(1), &mut Vec::new());
        a.step(compare, &mut out);
        settle(&mut [&mut *a, &mut *b], 0, out);
        assert!(a.is_idle() && b.is_idle());
    }
    panic!("not equal after {most} comparisons");
}

/// Copies `a` and `b` that hold `items` each, and then their own.
fn tags(
    limits: Limits,
    both: &[(u64, Tagged)],
    a: &[(u64, Tagged)],
    b: &[(u64, Tagged)],
) -> (Tags, Tags) {
    let (mut ca, mut cb) = (Tags::founded(limits), Tags::founded(limits));
    // Each is in the other's view.
    ca.step(Input::Entered(1), &mut Vec::new());
    cb.step(Input::Entered(0), &mut Vec::new());
    for (copy, own) in [(&mut ca, a), (&mut cb, b)] {
        for (n, item) in both.iter().chain(own) {
            copy.step(Input::Join(*n, item.clone()), &mut Vec::new());
        }
    }
    (ca, cb)
}

fn tag(version: u64, tag: u64) -> Tagged {
    Tagged { version, tag }
}

/// Items of equal rank that differ, in a large content and in one below
/// `eager`, which is claimed by its ranks: one comparison sends them,
/// whether the copies were known to differ or not.
#[test]
fn items_of_equal_rank_that_differ_are_sent() {
    for (count, eager) in [(50, 0), (5, Limits::default().eager)] {
        for differs in [false, true] {
            let limits = Limits {
                eager,
                ..Limits::default()
            };
            let both: Vec<_> = (0..count).map(|n| (n, tag(1, 0))).collect();
            let (mut a, mut b) = tags(limits, &both, &[(3, tag(2, 1))], &[(3, tag(2, 5))]);
            let rounds = compare_until_equal(&mut a, &mut b, differs, 1);
            println!("{count} names, differs {differs}: equal after {rounds} comparisons");
            assert_eq!(a.content().get(&3), Some(&tag(2, 5)));
        }
    }
}

/// Records every message between `a` and `b` until none is under way: at
/// most 100, or it panics, as copies that never end would send for ever.
fn messages(a: &mut Tags, b: &mut Tags, out: Vec<Output<u64, Tagged>>) -> Vec<String> {
    let mut queue: VecDeque<_> = out.into_iter().map(|o| (0, o)).collect();
    let mut seen = Vec::new();
    while let Some((from, o)) = queue.pop_front() {
        if let Output::Send(to, m) = o {
            assert!(seen.len() < 100, "no end: {:#?}", &seen[..10]);
            seen.push(format!("{m:?}"));
            let mut out = Vec::new();
            let copy = if to == 0 { &mut *a } else { &mut *b };
            copy.step(Input::Received(from, m), &mut out);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
    }
    seen
}

/// A copy behind in one name, and tied in another, asks by name; the
/// answer gives the one it lacks, and the tie shows in its check. One
/// comparison ends with both equal, with names claimed by their ranks at
/// once (the default `eager`) or after a digest, whether the copies were
/// known to differ or not.
#[test]
fn a_tie_beside_a_difference_in_an_answer_by_name() {
    for eager in [Limits::default().eager, 0] {
        for differs in [false, true] {
            let limits = Limits {
                eager,
                ..Limits::default()
            };
            let both: Vec<_> = (0..6).map(|n| (n, tag(1, 0))).collect();
            let (mut a, mut b) = tags(
                limits,
                &both,
                &[(3, tag(2, 1))],
                &[(2, tag(2, 0)), (3, tag(2, 5))],
            );
            let mut out = Vec::new();
            let compare = Input::Compare {
                with: 1,
                range: Range::all(),
                differs,
            };
            a.step(Input::Entered(1), &mut Vec::new());
            a.step(compare, &mut out);
            let seen = messages(&mut a, &mut b, out);
            // Known to differ, it claims its ranks at once, and needs no
            // question by name.
            let named = seen.iter().any(|m| m.contains("Named"));
            assert!(named || differs, "eager {eager}: {seen:#?}");
            assert_eq!(a.content().get(&2), Some(&tag(2, 0)));
            let at = format!("eager {eager}, differs {differs}: {seen:#?}");
            assert_eq!(a.content().get(&3), Some(&tag(2, 5)), "{at}");
            assert_eq!(
                a.content().digest(&Range::all()),
                b.content().digest(&Range::all()),
                "{at}"
            );
        }
    }
}

/// A copy that holds more of one name gives it, and the check it sends
/// beside shows the tie in another: the other copy compares that range. One
/// comparison ends with both equal, at the default `eager` and below it,
/// whether the copies were known to differ or not.
#[test]
fn a_tie_beside_a_given_item() {
    for eager in [Limits::default().eager, 0] {
        for differs in [false, true] {
            let limits = Limits {
                eager,
                ..Limits::default()
            };
            let both: Vec<_> = (0..6).map(|n| (n, tag(1, 0))).collect();
            let (mut a, mut b) = tags(
                limits,
                &both,
                &[(2, tag(2, 0)), (3, tag(2, 1))],
                &[(3, tag(2, 5))],
            );
            let mut out = Vec::new();
            let compare = Input::Compare {
                with: 1,
                range: Range::all(),
                differs,
            };
            a.step(Input::Entered(1), &mut Vec::new());
            a.step(compare, &mut out);
            let seen = messages(&mut a, &mut b, out);
            // Known to differ, it claims its ranks at once, and the other
            // copy answers them.
            let given = seen.iter().any(|m| m.starts_with("Give"));
            assert!(given || differs, "eager {eager}: {seen:#?}");
            assert_eq!(b.content().get(&2), Some(&tag(2, 0)));
            let at = format!("eager {eager}, differs {differs}: {seen:#?}");
            assert_eq!(a.content().get(&3), Some(&tag(2, 5)), "{at}");
            assert_eq!(
                a.content().digest(&Range::all()),
                b.content().digest(&Range::all()),
                "{at}"
            );
        }
    }
}

proptest! {
    /// Whatever ties in rank, two copies end with the join of both. Each
    /// comparison that ends with them still apart changed one of them, and
    /// each name changes at most once in each copy. Half of the time the
    /// copies differ in a tie alone: the same items, but for one of equal
    /// rank.
    #[test]
    fn copies_with_tied_ranks_end_with_the_join(
        a_items in prop::collection::btree_map(0u64..24, (0u64..3, 0u64..8), 1..24),
        b_drawn in prop::collection::btree_map(0u64..24, (0u64..3, 0u64..8), 0..24),
        pure in any::<bool>(),
        tied in any::<prop::sample::Index>(),
        eager in 0u64..400,
        differs in any::<bool>(),
    ) {
        let b_items = if pure {
            // The same, but one item whose tag differs in the same rank.
            let mut b = a_items.clone();
            let (_, (_, tag)) = b.iter_mut().nth(tied.index(a_items.len())).expect("an item");
            *tag = (*tag + 4) % 8;
            b
        } else {
            b_drawn
        };
        let limits = Limits { eager, ..Limits::default() };
        let (mut a, mut b) = (Tags::founded(limits), Tags::founded(limits));
        b.step(Input::Entered(0), &mut Vec::new());
        let mut join = std::collections::BTreeMap::new();
        for (copy, items) in [(&mut a, &a_items), (&mut b, &b_items)] {
            for (&n, &(version, tag)) in items {
                let item = Tagged { version, tag };
                copy.step(Input::Join(n, item.clone()), &mut Vec::new());
                join.entry(n).or_insert_with(|| item.clone()).join(&item);
            }
        }
        let names = a_items.len() + b_items.len();
        let rounds = compare_until_equal(&mut a, &mut b, differs, 2 * names + 1);
        prop_assert!(rounds <= 2 * names + 1);
        for (n, item) in &join {
            prop_assert_eq!(a.content().get(n), Some(item));
        }
    }
}

/// Checks that differ are compared apart. X asks Y about three ranges, and
/// Y, written to meanwhile, answers the first and the last by rank and cuts
/// the middle into parts. X gives in the first and the last, checks both,
/// and asks about the middle's parts. Both checks differ at Y, written to
/// in each range again, so Y compares both ranges with X, each on its own.
/// Their span would hold the middle, which X still asks about, and the two
/// exchanges could bring an item twice.
#[test]
fn checks_that_differ_are_compared_apart() {
    let limits = Limits {
        parts: 3,
        eager: 0,
        piece: 1000,
        sources: 2,
        kept: 4,
    };
    let (mut x, mut y) = (Copy::founded(limits), Copy::founded(limits));
    step(&mut x, Input::Entered(1));
    step(&mut y, Input::Entered(0));
    for n in [10, 20, 30] {
        step(&mut x, Input::Join(n, w(1)));
        step(&mut y, Input::Join(n, w(0)));
    }
    let compare = Input::Compare {
        with: 1,
        range: Range::all(),
        differs: true,
    };
    let one = |sent: Vec<Message<u64, Write>>| {
        let [m] = sent.try_into().expect("one message");
        m
    };
    let question = one(sends(&step(&mut x, compare), 1));
    let parts = one(sends(&step(&mut y, Input::Received(0, question)), 0));
    let question = one(sends(&step(&mut x, Input::Received(1, parts)), 1));
    let Message::Question(asks) = &question else {
        panic!("{question:?}");
    };
    assert_eq!(asks.len(), 3, "{asks:?}");
    // The middle range, [20, 30), is written to before Y answers.
    let middle = Range::new(Some(20), Some(30));
    step(&mut y, Input::Join(25, w(0)));
    let answer = one(sends(&step(&mut y, Input::Received(0, question)), 0));
    // The first and the last are written to before X's gift comes.
    step(&mut y, Input::Join(5, w(0)));
    step(&mut y, Input::Join(35, w(0)));
    let sent = sends(&step(&mut x, Input::Received(1, answer)), 1);
    let [give @ Message::Give(_, checks), Message::Question(parts)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert!(parts.iter().all(|a| middle.covers(&a.range)), "{parts:?}");
    let out = step(&mut y, Input::Received(0, give.clone()));
    let asked: Vec<Range<u64>> = sends(&out, 0)
        .into_iter()
        .flat_map(|m| match m {
            Message::Question(asks) => asks,
            _ => Vec::new(),
        })
        .map(|a| a.range)
        .collect();
    assert_eq!(asked.len(), 2, "each check apart: {asked:?}");
    for r in &asked {
        assert!(r.meet(&middle).is_empty(), "{r:?} holds names X asks about");
    }
    // Then they end with the same.
    let pending = vec![Output::Send(1, Message::Question(parts.clone()))];
    settle(&mut [&mut x, &mut y], 0, pending);
    settle(&mut [&mut x, &mut y], 1, out);
    assert_eq!(
        x.content().digest(&Range::all()),
        y.content().digest(&Range::all())
    );
}

/// What waits to be compared with one copy is bounded by `kept`, and held
/// back beyond it, not joined, as the gifts come in order. Y asks Z,
/// which answers only at the end, so what Y is to compare meanwhile waits.
/// X asks Y about five ranges, two more than Y's `kept` of 2 lends. Y
/// answers two by rank, the most it lends, cuts the one it was written to
/// in into parts, and answers the last two with its items, which bring no
/// check. X's gift checks those two ranges, which differ at Y, written to
/// again, and wait apart. Now Y lends nothing, so X's question about the
/// parts hears no answer by rank. Once Z answers, Y compares the two
/// ranges with X, each apart, and both end with the same.
#[test]
fn a_copy_that_names_more_ranges_than_the_limit_is_held_back() {
    let limits = Limits {
        parts: 5,
        eager: 0,
        piece: 1000,
        sources: 2,
        kept: 2,
    };
    let (mut x, mut y, mut z) = (
        Copy::founded(limits),
        Copy::founded(limits),
        Copy::founded(limits),
    );
    for (copy, others) in [(&mut x, [1, 2]), (&mut y, [0, 2]), (&mut z, [0, 1])] {
        for other in others {
            step(copy, Input::Entered(other));
        }
    }
    for n in [10, 20, 30, 40, 50] {
        step(&mut x, Input::Join(n, w(1)));
        step(&mut y, Input::Join(n, w(0)));
    }
    let one = |sent: Vec<Message<u64, Write>>| {
        let [m] = sent.try_into().expect("one message");
        m
    };
    let compare = |with| Input::Compare {
        with,
        range: Range::all(),
        differs: true,
    };
    let to_z = one(sends(&step(&mut y, compare(2)), 2));
    let question = one(sends(&step(&mut x, compare(1)), 1));
    let parts = one(sends(&step(&mut y, Input::Received(0, question)), 0));
    let question = one(sends(&step(&mut x, Input::Received(1, parts)), 1));
    let Message::Question(asks) = &question else {
        panic!("{question:?}");
    };
    assert_eq!(asks.len(), 5, "{asks:?}");
    let middle = Range::new(Some(20), Some(30));
    step(&mut y, Input::Join(25, w(0)));
    let answer = one(sends(&step(&mut y, Input::Received(0, question)), 0));
    let by_rank = |m: &Message<u64, Write>| match m {
        Message::Answer(replies) => replies
            .iter()
            .filter(|r| matches!(r.body, Body::Ranks(_)))
            .map(|r| r.range.clone())
            .collect(),
        _ => Vec::new(),
    };
    let ranked: Vec<Range<u64>> = by_rank(&answer);
    let apart = vec![Range::new(None, Some(20)), Range::new(Some(30), Some(40))];
    assert_eq!(ranked, apart, "held back: {answer:?}");
    step(&mut y, Input::Join(5, w(0)));
    step(&mut y, Input::Join(35, w(0)));
    let sent = sends(&step(&mut x, Input::Received(1, answer)), 1);
    let [give @ Message::Give(_, checks), Message::Question(asks)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let checked: Vec<Range<u64>> = checks.iter().map(|(r, _)| r.clone()).collect();
    assert_eq!(checked, apart, "{checks:?}");
    assert!(asks.iter().all(|a| middle.covers(&a.range)), "{asks:?}");
    let question = Message::Question(asks.clone());
    assert_eq!(
        sends(&step(&mut y, Input::Received(0, give.clone())), 0),
        []
    );
    // Two ranges wait for X, so Y lends it nothing more.
    let answer = one(sends(&step(&mut y, Input::Received(0, question)), 0));
    assert_eq!(by_rank(&answer), [], "lent beyond the limit: {answer:?}");
    let out = step(&mut x, Input::Received(1, answer));
    settle(&mut [&mut x, &mut y, &mut z], 0, out);
    // Once Z answers, Y compares the two ranges with X, apart.
    let answer = one(sends(&step(&mut z, Input::Received(1, to_z)), 1));
    let out = step(&mut y, Input::Received(2, answer));
    let asked = asked_of(&out, 0);
    assert_eq!(asked, apart, "joined: {asked:?}");
    settle(&mut [&mut x, &mut y, &mut z], 1, out);
    assert!(x.is_idle() && y.is_idle());
    assert_eq!(
        x.content().digest(&Range::all()),
        y.content().digest(&Range::all())
    );
}

/// The ranges that a copy asks `of` about in `out`.
fn asked_of(out: &[Output<u64, Write>], of: WorkerId) -> Vec<Range<u64>> {
    sends(out, of)
        .into_iter()
        .flat_map(|m| match m {
            Message::Question(asks) => asks,
            _ => Vec::new(),
        })
        .map(|a| a.range)
        .collect()
}

/// A question about `ranges` from a copy that holds `holds`, which claims
/// its digest of each.
fn question(holds: &Copy, ranges: &[Range<u64>]) -> Message<u64, Write> {
    let asks = ranges.iter().map(|r| Ask {
        range: r.clone(),
        claim: Claim::Digest(holds.content().digest(r)),
        cover: false,
    });
    Message::Question(asks.collect())
}

/// A gift that checks `ranges` as `holds` holds them.
fn checks(holds: &Copy, ranges: &[Range<u64>]) -> Message<u64, Write> {
    let checks = ranges
        .iter()
        .map(|r| (r.clone(), holds.content().digest(r)));
    Message::Give(Vec::new(), checks.collect())
}

/// Whether `sent` is one answer, with a reply by rank to each range asked.
fn by_rank_alone(sent: &[Message<u64, Write>], asked: usize) -> bool {
    let [Message::Answer(replies)] = sent else {
        return false;
    };
    replies.len() == asked && replies.iter().all(|r| matches!(r.body, Body::Ranks(_)))
}

/// A holds 12@0 and 32@0. B is to hold 10@1 and 30@1.
fn twelve_and_thirty_two(limits: Limits) -> Copy {
    let mut a = Copy::founded(limits);
    step(&mut a, Input::Join(12, w(0)));
    step(&mut a, Input::Join(32, w(0)));
    a
}

fn low() -> Range<u64> {
    Range::new(Some(10), Some(20))
}

fn high() -> Range<u64> {
    Range::new(Some(30), Some(40))
}

/// A gift without checks takes nothing that was lent. A asks B, which
/// joins, about [0, 10) before B covers it, so B keeps the question. B then
/// covers all, answers the kept question with its items, and answers A's
/// next question, about [10, 20) and [30, 40), by rank. A's gift for the
/// kept answer comes first and carries no check. The gift for the answers
/// by rank checks both ranges, which differ at B, written to meanwhile, so
/// B compares them with A, each apart, as both were lent.
#[test]
fn a_gift_for_a_kept_answer_takes_nothing_lent() {
    let (a, c) = (0, 2);
    let mut b = Copy::joining(limits());
    for other in [a, c] {
        step(&mut b, Input::Entered(other));
    }
    step(&mut b, Input::CatchUp(vec![c]));
    let q0 = Message::Question(vec![Ask {
        range: Range::new(Some(0), Some(10)),
        claim: Claim::Digest(Digest::default()),
        cover: true,
    }]);
    let sent = sends(&step(&mut b, Input::Received(a, q0)), a);
    let [Message::Answer(replies)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert!(replies.iter().all(|r| r.body == Body::Later), "{replies:?}");
    // Its source answers. B covers all, and answers the kept question.
    let whole = Message::Answer(vec![Reply {
        range: Range::all(),
        body: Body::Lacks(vec![(5, w(1)), (10, w(1)), (30, w(1))]),
        covers: Cover::Yes,
    }]);
    let sent = sends(&step(&mut b, Input::Received(c, whole)), a);
    assert!(b.is_whole());
    assert_eq!(sent.len(), 1, "the kept answer: {sent:?}");
    let mine = twelve_and_thirty_two(limits());
    let both = [low(), high()];
    let sent = sends(&step(&mut b, Input::Received(a, question(&mine, &both))), a);
    assert!(by_rank_alone(&sent, 2), "{sent:?}");
    // The gift for the kept answer, then writes, then the gift for the
    // answers by rank.
    let kept_gift = Message::Give(vec![(3, w(0))], Vec::new());
    assert_eq!(sends(&step(&mut b, Input::Received(a, kept_gift)), a), []);
    step(&mut b, Input::Join(17, w(0)));
    step(&mut b, Input::Join(37, w(0)));
    let out = step(&mut b, Input::Received(a, checks(&mine, &both)));
    assert_eq!(asked_of(&out, a), both, "the checks were lent");
}

/// Y answers two questions of X by rank, one about [10, 20) and then one
/// about [30, 40), while it asks Z. The gift for the second comes first,
/// as a second link between them may bring it, and takes what the second
/// answer lent. The gift for the first then finds nothing lent, and its
/// check waits as a range that covers it. Once Z answers, Y compares both
/// ranges with X, and they end with the same there.
#[test]
fn gifts_that_come_in_another_order_are_compared() {
    let (mut x, mut y, mut z) = (
        twelve_and_thirty_two(limits()),
        Copy::founded(limits()),
        Copy::founded(limits()),
    );
    for (copy, others) in [(&mut x, [1, 2]), (&mut y, [0, 2]), (&mut z, [0, 1])] {
        for other in others {
            step(copy, Input::Entered(other));
        }
    }
    step(&mut y, Input::Join(10, w(1)));
    step(&mut y, Input::Join(30, w(1)));
    let compare = Input::Compare {
        with: 2,
        range: Range::all(),
        differs: true,
    };
    let to_z = sends(&step(&mut y, compare), 2);
    for range in [low(), high()] {
        let sent = sends(&step(&mut y, Input::Received(0, question(&x, &[range]))), 0);
        assert!(by_rank_alone(&sent, 1), "{sent:?}");
    }
    step(&mut y, Input::Join(15, w(0)));
    step(&mut y, Input::Join(35, w(0)));
    for range in [high(), low()] {
        let out = step(&mut y, Input::Received(0, checks(&x, &[range])));
        assert_eq!(asked_of(&out, 0), [], "Y asks Z first");
    }
    let [to_z] = to_z.try_into().expect("one question");
    let answer = sends(&step(&mut z, Input::Received(1, to_z)), 1);
    let [answer] = answer.try_into().expect("one answer");
    let out = step(&mut y, Input::Received(2, answer));
    assert_eq!(asked_of(&out, 0), [low(), high()], "both are compared");
    settle(&mut [&mut x, &mut y, &mut z], 1, out);
    for range in [low(), high()] {
        assert_eq!(x.content().digest(&range), y.content().digest(&range));
    }
}

/// The ranges that a copy asks `of` to compare in `out`, by a digest.
fn compared_of(out: &[Output<u64, Write>], of: WorkerId) -> Vec<Range<u64>> {
    let compares = sends(out, of).into_iter().filter_map(|m| match m {
        Message::Compare(range, ..) => Some(range),
        _ => None,
    });
    compares.collect()
}

/// X leaves Y's view and comes back between Y's answer by rank and X's
/// gift, which then finds nothing lent. Y does not read its check, and
/// compares the range that covers it with X, by a digest, as it is not
/// known to differ.
#[test]
fn a_gift_after_a_leave_and_a_return_is_compared() {
    let x = twelve_and_thirty_two(limits());
    let mut y = Copy::founded(limits());
    step(&mut y, Input::Entered(0));
    step(&mut y, Input::Join(10, w(1)));
    let sent = sends(&step(&mut y, Input::Received(0, question(&x, &[low()]))), 0);
    assert!(by_rank_alone(&sent, 1), "{sent:?}");
    step(&mut y, Input::Join(15, w(0)));
    step(&mut y, Input::Left(0));
    step(&mut y, Input::Entered(0));
    let out = step(&mut y, Input::Received(0, checks(&x, &[low()])));
    assert_eq!(compared_of(&out, 0), [low()]);
}

/// A gift that comes while its giver is outside the view is dropped, as
/// nothing is compared with a worker outside it. The program's next
/// comparison after the giver enters again finds that range.
#[test]
fn a_gift_while_its_giver_is_outside_the_view_is_dropped() {
    let mut x = twelve_and_thirty_two(limits());
    let mut y = Copy::founded(limits());
    step(&mut x, Input::Entered(1));
    step(&mut y, Input::Entered(0));
    step(&mut y, Input::Join(10, w(1)));
    let sent = sends(&step(&mut y, Input::Received(0, question(&x, &[low()]))), 0);
    assert!(by_rank_alone(&sent, 1), "{sent:?}");
    step(&mut y, Input::Join(15, w(0)));
    step(&mut y, Input::Left(0));
    let out = step(&mut y, Input::Received(0, checks(&x, &[low()])));
    assert_eq!(sends(&out, 0), [], "dropped");
    assert_eq!(sends(&step(&mut y, Input::Entered(0)), 0), [], "dropped");
    let compare = Input::Compare {
        with: 0,
        range: Range::all(),
        differs: false,
    };
    let out = step(&mut y, compare);
    settle(&mut [&mut x, &mut y], 1, out);
    assert_eq!(x.content().digest(&low()), y.content().digest(&low()));
}

/// A copy takes apart no more checks than it lent, and does not read the
/// rest. Y holds five names. A gift from X that checks five ranges apart,
/// none of them lent, each of which differs, starts one comparison, by a
/// digest, of the one range that covers them.
#[test]
fn unlent_checks_wait_as_one_range() {
    let limits = Limits {
        kept: 2,
        ..limits()
    };
    let mut y = Copy::founded(limits);
    step(&mut y, Input::Entered(0));
    let names = [10, 20, 30, 40, 50];
    for n in names {
        step(&mut y, Input::Join(n, w(1)));
    }
    let ranges = names.map(|n| Range::new(Some(n), Some(n + 5)));
    let checks: Vec<_> = ranges
        .iter()
        .map(|r| (r.clone(), Digest::default()))
        .collect();
    let out = step(
        &mut y,
        Input::Received(0, Message::Give(Vec::new(), checks)),
    );
    let covering = Range::new(Some(10), Some(55));
    assert_eq!(asked_of(&out, 0), [], "not known to differ");
    assert_eq!(compared_of(&out, 0), [covering], "one range");
}

/// With `kept` 2, Y waits to compare two ranges apart with X, both lent,
/// while it asks Z. A late gift then checks a third range, beyond what was
/// lent, and all that waits for X becomes one range. Once Z answers, Y
/// asks X about that one range.
#[test]
fn unlent_checks_join_what_waits_past_kept() {
    let limits = Limits {
        kept: 2,
        ..limits()
    };
    let (mut x, mut y, mut z) = (
        twelve_and_thirty_two(limits),
        Copy::founded(limits),
        Copy::founded(limits),
    );
    for (copy, others) in [(&mut x, [1, 2]), (&mut y, [0, 2]), (&mut z, [0, 1])] {
        for other in others {
            step(copy, Input::Entered(other));
        }
    }
    step(&mut y, Input::Join(10, w(1)));
    step(&mut y, Input::Join(30, w(1)));
    let compare = Input::Compare {
        with: 2,
        range: Range::all(),
        differs: true,
    };
    let to_z = sends(&step(&mut y, compare), 2);
    let both = [low(), high()];
    let sent = sends(&step(&mut y, Input::Received(0, question(&x, &both))), 0);
    assert!(by_rank_alone(&sent, 2), "{sent:?}");
    step(&mut y, Input::Join(15, w(0)));
    step(&mut y, Input::Join(35, w(0)));
    let out = step(&mut y, Input::Received(0, checks(&x, &both)));
    assert_eq!(asked_of(&out, 0), [], "Y asks Z first");
    let late = checks(&x, &[Range::new(Some(50), Some(60))]);
    assert_eq!(asked_of(&step(&mut y, Input::Received(0, late)), 0), []);
    let [to_z] = to_z.try_into().expect("one question");
    let answer = sends(&step(&mut z, Input::Received(1, to_z)), 1);
    let [answer] = answer.try_into().expect("one answer");
    let out = step(&mut y, Input::Received(2, answer));
    let all = Range::new(Some(10), Some(60));
    assert_eq!(asked_of(&out, 0), [all], "joined past kept");
}
