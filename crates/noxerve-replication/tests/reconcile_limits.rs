//! Copies whose limits differ read each other: what a copy reads is bounded
//! by the protocol's limits ([`Limits::MOST`]), the same for every copy, and
//! a copy's own limits bound only what it asks and sends. And a changed
//! byte of a message is refused, by the encoding, by what no copy sends, or
//! by the one form of each message.

use std::collections::VecDeque;

use noxerve_machine::Machine;
use noxerve_replication::reconcile::{
    Encoded, Frame, Input, Item, Limits, Message, Output, Range, Reconciler,
};

/// Joins by (version, tag); ranks by version and a 2-bit fingerprint of the
/// tag.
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
        u128::from_be_bytes(h.as_bytes()[..16].try_into().expect("16 bytes"))
    }

    fn weight(&self, _: &u64) -> u64 {
        80
    }

    const RANKED: bool = true;

    fn rank(&self) -> Option<u128> {
        Some(u128::from(self.version) << 64 | u128::from(self.tag % 4))
    }
}

impl Encoded<u64> for Tagged {
    type Name = u64;
    type Entry = (u64, u64, u64);

    fn name(n: &u64) -> u64 {
        *n
    }

    fn entry(&self, n: &u64) -> (u64, u64, u64) {
        (*n, self.version, self.tag)
    }

    fn read_name(f: u64) -> Option<u64> {
        Some(f)
    }

    fn read_entry((n, version, tag): (u64, u64, u64)) -> Option<(u64, Self)> {
        Some((n, Tagged { version, tag }))
    }
}

type T = Reconciler<u64, Tagged>;

/// Delivers every message between `copies` as bytes, until none is under
/// way, starting with `out` of copy 0. Gives the messages; panics if one is
/// refused.
fn settle(copies: &mut [&mut T], out: Vec<Output<u64, Tagged>>) -> Vec<Message<u64, Tagged>> {
    let mut queue: VecDeque<_> = out.into_iter().map(|o| (0, o)).collect();
    let mut sent = Vec::new();
    while let Some((from, o)) = queue.pop_front() {
        if let Output::Send(to, m) = o {
            let bytes = m.encode();
            let read = Message::<u64, Tagged>::decode(&bytes);
            assert_eq!(read.as_ref(), Some(&m), "{to} refuses {from}'s message");
            sent.push(m.clone());
            let mut out = Vec::new();
            copies[to as usize].step(Input::Received(from, m), &mut out);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
    }
    sent
}

/// Copies with the largest limits and the least, each way round: each
/// reads all that the other sends, and they end equal.
#[test]
fn copies_with_different_limits_read_each_other() {
    let most = Limits::MOST;
    let least = Limits {
        parts: 2,
        eager: 0,
        piece: 1024,
        sources: 1,
        kept: 1,
    };
    for (la, lb) in [(least, most), (most, least)] {
        let (mut a, mut b) = (T::founded(la), T::founded(lb));
        b.step(Input::Entered(0), &mut Vec::new());
        for n in 0..2000 {
            b.step(
                Input::Join(n, Tagged { version: 1, tag: n }),
                &mut Vec::new(),
            );
        }
        for n in (0..2000).step_by(7) {
            a.step(
                Input::Join(n, Tagged { version: 2, tag: n }),
                &mut Vec::new(),
            );
        }
        a.step(
            Input::Join(5000, Tagged { version: 1, tag: 0 }),
            &mut Vec::new(),
        );
        for differs in [true, false] {
            let mut out = Vec::new();
            let compare = Input::Compare {
                with: 1,
                range: Range::all(),
                differs,
            };
            a.step(Input::Entered(1), &mut Vec::new());
            a.step(compare, &mut out);
            settle(&mut [&mut a, &mut b], out);
        }
        assert_eq!(
            a.content().digest(&Range::all()),
            b.content().digest(&Range::all())
        );
    }
}

/// What one flipped bit of honest messages comes to: bytes that don't
/// decode, a form that no copy sends, bytes that are not the form of what
/// they give, or another message that some copy sends. Each refusal is
/// reached.
#[test]
fn flipped_bits_reach_each_refusal() {
    let limits = Limits {
        parts: 3,
        eager: 40,
        piece: 400,
        sources: 2,
        kept: 2,
    };
    let (mut a, mut b) = (T::founded(limits), T::founded(limits));
    b.step(Input::Entered(0), &mut Vec::new());
    for n in 0..12 {
        b.step(
            Input::Join(n * 3, Tagged { version: 1, tag: n }),
            &mut Vec::new(),
        );
        if n % 2 == 0 {
            a.step(
                Input::Join(n * 3, Tagged { version: 0, tag: n }),
                &mut Vec::new(),
            );
        }
    }
    let mut out = Vec::new();
    let compare = Input::Compare {
        with: 1,
        range: Range::all(),
        differs: true,
    };
    a.step(Input::Entered(1), &mut Vec::new());
    a.step(compare, &mut out);
    let sent = settle(&mut [&mut a, &mut b], out);
    let (mut undecoded, mut refused, mut other_form, mut read) = (0, 0, 0, 0);
    for m in &sent {
        let bytes = m.encode();
        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut changed = bytes.clone();
                changed[at] ^= 1 << bit;
                match ciborium::from_reader::<Frame<u64, (u64, u64, u64)>, _>(changed.as_slice()) {
                    Err(_) => undecoded += 1,
                    Ok(frame) => match Message::<u64, Tagged>::read(frame) {
                        None => refused += 1,
                        Some(_) => match Message::<u64, Tagged>::decode(&changed) {
                            Some(m) => {
                                assert_eq!(m.encode(), changed);
                                read += 1;
                            }
                            None => other_form += 1,
                        },
                    },
                }
            }
        }
    }
    println!(
        "{} messages: {undecoded} changes don't decode, {refused} are refused as no copy sends \
         them, {other_form} are not the form of what they give, {read} are other messages",
        sent.len()
    );
    assert!(undecoded > 0 && refused > 0 && other_form > 0);
}

/// An answer of many small replies, each by rank. The copy that takes it
/// gives in each, and checks each range it gave in. Neighbours join into
/// their span, so the gift carries no more checks than a copy reads, and
/// the other copy reads it. This is a guard against an answer that no live
/// copy sends today, as a question names at most `parts` ranges and the
/// pieces of an answer from a copy whose coverage is fragmented carry
/// items, not ranks.
#[test]
fn a_gift_after_a_fragmented_answer_carries_few_checks() {
    use noxerve_replication::reconcile::{Body, Cover, Reply};
    let rank = |version: u64| u128::from(version) << 64;
    let mut a = T::founded(Limits::MOST);
    for n in 0..300 {
        a.step(
            Input::Join(n, Tagged { version: 1, tag: 0 }),
            &mut Vec::new(),
        );
    }
    a.step(Input::Entered(1), &mut Vec::new());
    // A reply per even name, each of a range of its own, holding it older.
    let replies = (0..150u64).map(|k| Reply {
        range: Range::new(Some(2 * k), Some(2 * k + 1)),
        body: Body::Ranks(vec![(2 * k, rank(0))]),
        covers: Cover::Yes,
    });
    let mut out = Vec::new();
    a.step(
        Input::Received(1, Message::Answer(replies.collect())),
        &mut out,
    );
    let gifts: Vec<_> = out
        .iter()
        .filter_map(|o| match o {
            Output::Send(1, m @ Message::Give(items, checks)) => Some((m, items, checks)),
            _ => None,
        })
        .collect();
    let [(message, items, checks)] = gifts.as_slice() else {
        panic!("{out:?}");
    };
    assert_eq!(items.len(), 150, "each reply gives its name");
    assert!(
        !checks.is_empty() && checks.len() <= Limits::MOST.parts,
        "{}",
        checks.len()
    );
    let read = Message::<u64, Tagged>::decode(&message.encode());
    assert_eq!(read.as_ref(), Some(*message), "read by the other copy");
    // The spans cover every range given in, in order and apart.
    for k in 0..150 {
        assert!(checks.iter().any(|(r, _)| r.contains(&(2 * k))), "{k}");
    }
    let ends: Vec<_> = checks.iter().map(|(r, _)| (r.from, r.to)).collect();
    assert!(ends.windows(2).all(|w| w[0].1 <= w[1].0), "{ends:?}");
}

/// A joining copy takes from its source an answer of many small replies,
/// and one of them cuts its range into parts, which the copy asks about
/// next. It checks the ranges it gave in, neighbours joined into spans, and
/// no span holds a name that it still asks about. Otherwise the source
/// would compare that range with it while it asks about it, and an item
/// could cross twice. Spans end before such a name, so the gift still
/// carries no more checks than a copy reads.
/// A guard, as the test before it is, against an answer that no live copy
/// sends today.
#[test]
fn a_gift_checks_no_span_over_names_its_copy_still_asks_about() {
    use noxerve_replication::reconcile::{Body, Cover, Digest, Reply};
    let rank = |version: u64| u128::from(version) << 64;
    let mut a = T::joining(Limits::MOST);
    a.step(Input::Entered(1), &mut Vec::new());
    for n in 0..300 {
        a.step(
            Input::Join(n, Tagged { version: 1, tag: 0 }),
            &mut Vec::new(),
        );
    }
    let mut out = Vec::new();
    a.step(Input::CatchUp(vec![1]), &mut out);
    assert!(
        matches!(out.as_slice(), [Output::Send(1, Message::Question(_))]),
        "{out:?}"
    );
    // Replies that tile all names, two each, holding the even one older; the
    // one about 152 and 153 cuts them into two parts that differ.
    let asked = Range::new(Some(152), Some(154));
    let replies = (0..150u64).map(|k| {
        let from = (k > 0).then_some(2 * k);
        let to = (k < 149).then_some(2 * k + 2);
        let body = if k == 76 {
            Body::Parts(vec![
                (Some(152), Digest::default()),
                (Some(153), Digest::default()),
            ])
        } else {
            Body::Ranks(vec![(2 * k, rank(0))])
        };
        Reply {
            range: Range::new(from, to),
            body,
            covers: Cover::Yes,
        }
    });
    let mut out = Vec::new();
    a.step(
        Input::Received(1, Message::Answer(replies.collect())),
        &mut out,
    );
    let gifts: Vec<_> = out
        .iter()
        .filter_map(|o| match o {
            Output::Send(1, m @ Message::Give(_, checks)) => Some((m, checks)),
            _ => None,
        })
        .collect();
    let [(message, checks)] = gifts.as_slice() else {
        panic!("{out:?}");
    };
    assert!(checks.len() <= Limits::MOST.parts, "{}", checks.len());
    let read = Message::<u64, Tagged>::decode(&message.encode());
    assert_eq!(read.as_ref(), Some(*message), "read by the other copy");
    // It asks about the parts next.
    let questions: Vec<Range<u64>> = out
        .iter()
        .filter_map(|o| match o {
            Output::Send(1, Message::Question(asks)) => Some(asks),
            _ => None,
        })
        .flatten()
        .map(|ask| ask.range.clone())
        .collect();
    assert!(
        questions.iter().any(|r| !r.meet(&asked).is_empty()),
        "{questions:?}"
    );
    // No span holds a name it asks about, and the spans cover every range
    // given in.
    for (r, _) in checks.iter() {
        for q in &questions {
            assert!(r.meet(q).is_empty(), "{r:?} holds {q:?}");
        }
    }
    for n in (0..300).filter(|n| !asked.contains(n)) {
        assert!(checks.iter().any(|(r, _)| r.contains(&n)), "{n}");
    }
}
