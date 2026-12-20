//! Tests of the form in a frame: each message comes back as it was, what no
//! copy sends is refused, bytes are read only if they are a message's own,
//! and the weight that bounds a message is near what it takes.

use proptest::prelude::*;

use super::{Asked, Claimed, Covers, Encoded, Frame, Holds, Replied, Sum};
use crate::reconcile::message::{Ask, Body, Claim, Cover, Message, Reply};
use crate::reconcile::{Digest, Item, Limits, Range, Ranges};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Text(String);

impl Item<u64> for Text {
    fn join(&mut self, other: &Self) -> bool {
        let larger = other.0 > self.0;
        if larger {
            self.clone_from(other);
        }
        larger
    }

    fn hash128(&self, name: &u64) -> u128 {
        u128::from(*name)
    }

    fn weight(&self, _: &u64) -> u64 {
        12 + self.0.len() as u64
    }

    const RANKED: bool = true;

    /// Texts of up to 16 letters from a to z, in base 27, as their order
    /// is.
    fn rank(&self) -> Option<u128> {
        let mut rank = 0u128;
        for at in 0..16 {
            let digit = match self.0.as_bytes().get(at) {
                Some(c @ b'a'..=b'z') => u128::from(c - b'a' + 1),
                Some(_) => return None,
                None => 0,
            };
            rank = rank * 27 + digit;
        }
        (self.0.len() <= 16).then_some(rank)
    }
}

/// A text without ranks.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Plain(String);

impl Item<u64> for Plain {
    fn join(&mut self, other: &Self) -> bool {
        Text(self.0.clone()).join(&Text(other.0.clone()))
    }

    fn hash128(&self, name: &u64) -> u128 {
        u128::from(*name)
    }

    fn weight(&self, _: &u64) -> u64 {
        12 + self.0.len() as u64
    }
}

impl Encoded<u64> for Plain {
    type Name = u64;
    type Entry = (u64, String);

    fn name(name: &u64) -> u64 {
        *name
    }

    fn entry(&self, name: &u64) -> (u64, String) {
        (*name, self.0.clone())
    }

    fn read_name(form: u64) -> Option<u64> {
        Some(form)
    }

    fn read_entry((name, text): (u64, String)) -> Option<(u64, Self)> {
        Some((name, Plain(text)))
    }
}

impl Encoded<u64> for Text {
    type Name = u64;
    type Entry = (u64, String);

    fn name(name: &u64) -> u64 {
        *name
    }

    fn entry(&self, name: &u64) -> (u64, String) {
        (*name, self.0.clone())
    }

    fn read_name(form: u64) -> Option<u64> {
        Some(form)
    }

    fn read_entry((name, text): (u64, String)) -> Option<(u64, Self)> {
        Some((name, Text(text)))
    }
}

type M = Message<u64, Text>;

fn range() -> impl Strategy<Value = Range<u64>> {
    (
        prop::option::of(any::<u64>()),
        prop::option::of(any::<u64>()),
    )
        .prop_map(|(a, b)| match (a, b) {
            (Some(a), Some(b)) => Range::new(Some(a.min(b)), Some(a.max(b))),
            (a, b) => Range::new(a, b),
        })
        .prop_filter("it holds a name", |r| !r.is_empty())
}

fn digest() -> impl Strategy<Value = Digest> {
    (any::<u64>(), any::<u64>(), any::<u128>()).prop_map(|(count, length, hash)| Digest {
        count,
        length,
        hash,
    })
}

/// Items within `r`, in order.
fn items(r: &Range<u64>) -> BoxedStrategy<Vec<(u64, Text)>> {
    let (from, to) = (r.from.unwrap_or(0), r.to.unwrap_or(u64::MAX));
    prop::collection::btree_map(from..to, "[a-z]{0,9}".prop_map(Text), 0..4)
        .prop_map(|m| m.into_iter().collect())
        .boxed()
}

/// The names of `items`, each with a rank drawn from `ranks`.
fn ranked(items: &[(u64, Text)], ranks: &[u128]) -> Vec<(u64, u128)> {
    let rank = |at: usize| ranks.get(at).copied().unwrap_or(0);
    items
        .iter()
        .enumerate()
        .map(|(at, (n, _))| (*n, rank(at)))
        .collect()
}

fn ranks() -> impl Strategy<Value = Vec<u128>> {
    prop::collection::vec(any::<u128>(), 4)
}

fn ask() -> impl Strategy<Value = Ask<u64, Text>> {
    (range(), digest(), 0..4, any::<bool>(), ranks()).prop_flat_map(
        |(range, d, which, cover, ranks)| {
            items(&range).prop_map(move |items| Ask {
                range: range.clone(),
                claim: match which {
                    0 => Claim::Items(items),
                    1 => Claim::Ranks(ranked(&items, &ranks)),
                    2 => {
                        let named = ranked(&items, &ranks).into_iter();
                        let none = |(at, (n, r))| (n, (at % 2 == 0).then_some(r));
                        Claim::Named(named.enumerate().map(none).collect())
                    }
                    _ => Claim::Digest(d),
                },
                cover,
            })
        },
    )
}

fn reply() -> impl Strategy<Value = Reply<u64, Text>> {
    let parts = prop::collection::vec((prop::option::of(any::<u64>()), digest()), 1..4);
    let covers = prop::sample::select(vec![Cover::No, Cover::MayLack, Cover::Yes]);
    (range(), parts, covers, 0..7, ranks()).prop_flat_map(|(range, parts, covers, which, ranks)| {
        (items(&range), items(&range)).prop_map(move |(items, wanted)| Reply {
            range: range.clone(),
            body: match which {
                0 => Body::Equal,
                1 => Body::Items(items),
                2 => Body::Lacks(items),
                3 => Body::Parts(parts.clone()),
                4 => Body::Ranks(ranked(&items, &ranks)),
                5 => Body::Ranked(items, wanted.into_iter().map(|(n, _)| n).collect()),
                _ => Body::Later,
            },
            covers,
        })
    })
}

/// Messages that a copy with the default limits sends.
fn message() -> impl Strategy<Value = M> {
    prop_oneof![
        (range(), digest(), prop::collection::vec(range(), 0..4)).prop_map(|(r, d, unsure)| {
            // In order, apart, and within the range compared.
            let mut doubts = Ranges::none();
            for u in unsure {
                doubts.insert(u.meet(&r));
            }
            Message::Compare(r.clone(), d, doubts.iter().cloned().collect())
        }),
        prop::collection::vec(ask(), 1..4).prop_map(Message::Question),
        prop::collection::vec(reply(), 1..4).prop_map(Message::Answer),
        (items(&Range::all()), prop::option::of(range()))
            .prop_filter("something given", |(items, rest)| !items.is_empty()
                || rest.is_some())
            .prop_map(|(items, rest)| Message::Give(items, rest)),
    ]
}

fn encoded(m: &M) -> Vec<u8> {
    m.encode()
}

fn limits() -> Limits {
    Limits::default()
}

proptest! {
    #[test]
    fn a_message_comes_back(m in message()) {
        prop_assert_eq!(M::decode(&m.encode(), &limits()), Some(m));
    }

    /// Bytes are read only if they are the bytes of what they give: so each
    /// message has one form, and a copy that reads a message reads what the
    /// sender wrote. Changed bytes of a message, and any bytes at all.
    #[test]
    fn bytes_are_read_only_as_the_encoding_of_what_they_give(
        m in message(),
        at in any::<usize>(),
        flip in 1u8..=255,
        extra in prop::collection::vec(any::<u8>(), 0..3),
        noise in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        let mut changed = m.encode();
        let at = at % changed.len();
        changed[at] ^= flip;
        let mut longer = m.encode();
        longer.extend(&extra);
        for bytes in [changed, longer, noise] {
            if let Some(read) = M::decode(&bytes, &limits()) {
                prop_assert_eq!(read.encode(), bytes);
            }
        }
    }

    /// The weight leaves out field names and the like: at most 64 bytes for
    /// each range, and 16 for the message.
    #[test]
    fn the_weight_is_near_the_size(m in message()) {
        let ranges = match &m {
            Message::Compare(..) | Message::Give(..) => 1,
            Message::Question(asks) => asks.len() as u64,
            Message::Answer(replies) => replies.len() as u64,
        };
        let (size, weight) = (encoded(&m).len() as u64, m.weight());
        prop_assert!(size <= weight + 64 * ranges + 16, "{size} for {weight}");
    }

}

#[test]
fn what_no_copy_sends_is_refused() {
    let digest = Sum::from(Digest::default());
    let some = |a, b| (Some(a), Some(b));
    let compare = |range, doubts| Frame::Compare {
        range,
        digest,
        doubts,
    };
    let reply = |holds| Replied {
        range: some(2, 9),
        covers: Covers::Yes,
        holds,
    };
    let text = |n: u64| (n, String::new());
    let answer = |entries| Frame::Answer(vec![reply(Holds::Entries(entries))]);
    let ranks = |ranks| Frame::Answer(vec![reply(Holds::Ranks(ranks))]);
    let parts = |n: u64| {
        Frame::Answer(vec![reply(Holds::Parts(
            (0..n).map(|_| (None, digest)).collect(),
        ))])
    };
    let ask = |claim| Asked {
        range: some(2, 9),
        claim,
        cover: false,
    };
    let give = |entries, rest| Frame::Give { entries, rest };
    let limits = Limits {
        parts: 3,
        ..Limits::default()
    };
    let many = |n: u64| {
        (0..n)
            .map(|i| some(10 + 2 * i, 11 + 2 * i))
            .collect::<Vec<_>>()
    };
    for (frame, good) in [
        (compare(some(2, 9), vec![some(3, 4)]), true),
        (compare(some(2, 9), vec![some(3, 4), some(4, 6)]), true),
        (compare(some(2, 2), vec![]), false),
        (compare(some(2, 9), vec![some(3, 10)]), false),
        (compare(some(2, 9), vec![some(4, 4)]), false),
        (compare(some(2, 9), vec![some(5, 6), some(3, 4)]), false),
        (compare(some(2, 9), vec![some(3, 5), some(4, 6)]), false),
        (compare((Some(10), None), many(3)), true),
        (compare((Some(10), None), many(4)), false),
        (answer(vec![text(2), text(8)]), true),
        (answer(vec![text(8), text(2)]), false),
        (answer(vec![text(2), text(2)]), false),
        (answer(vec![text(9)]), false),
        (Frame::Answer(vec![]), false),
        (ranks(vec![(2, 7), (8, 1)]), true),
        (ranks(vec![(8, 7), (2, 1)]), false),
        (ranks(vec![(9, 7)]), false),
        (
            Frame::Answer(vec![reply(Holds::Ranked(vec![], vec![]))]),
            true,
        ),
        (parts(1), true),
        (parts(3), true),
        (parts(0), false),
        (parts(4), false),
        (Frame::Question(vec![ask(Claimed::Digest(digest))]), true),
        (Frame::Question(vec![]), false),
        (
            Frame::Question(vec![ask(Claimed::Digest(digest)); 4]),
            false,
        ),
        (give(vec![text(2), text(8)], None), true),
        (give(vec![], Some(some(2, 9))), true),
        (give(vec![], None), false),
        (give(vec![text(8), text(2)], None), false),
        (give(vec![text(2), text(2)], None), false),
    ] {
        assert_eq!(M::read(frame.clone(), &limits).is_some(), good, "{frame:?}");
    }
    // Ranks of items that have none.
    for (frame, good) in [
        (answer(vec![text(2)]), true),
        (ranks(vec![(2, 7)]), false),
        (
            Frame::Answer(vec![reply(Holds::Ranked(vec![], vec![]))]),
            false,
        ),
        (
            Frame::Question(vec![ask(Claimed::Ranks(vec![(2, 7)]))]),
            false,
        ),
        (
            Frame::Question(vec![ask(Claimed::Named(vec![(2, None)]))]),
            false,
        ),
    ] {
        let read = Message::<u64, Plain>::read(frame.clone(), &limits);
        assert_eq!(read.is_some(), good, "{frame:?}");
    }
}
