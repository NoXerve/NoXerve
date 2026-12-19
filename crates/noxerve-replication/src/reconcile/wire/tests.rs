//! Tests of the form in a frame: each message comes back as it was, what no
//! copy sends is refused, and the weight that bounds a message is near what
//! it takes.

use proptest::prelude::*;

use super::{Covers, Encoded, Form, Frame, Holds, Replied, Sum};
use crate::reconcile::message::{Ask, Body, Claim, Cover, Message, Reply};
use crate::reconcile::{Digest, Item, Range};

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
    let parts = prop::collection::vec((prop::option::of(any::<u64>()), digest()), 0..4);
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

fn message() -> impl Strategy<Value = M> {
    prop_oneof![
        (range(), digest(), prop::collection::vec(range(), 0..4)).prop_map(|(r, d, unsure)| {
            let within = unsure.iter().map(|u| u.meet(&r)).filter(|u| !u.is_empty());
            Message::Compare(r.clone(), d, within.collect())
        }),
        prop::collection::vec(ask(), 0..4).prop_map(Message::Question),
        prop::collection::vec(reply(), 0..4).prop_map(Message::Answer),
        (items(&Range::all()), prop::option::of(range()))
            .prop_map(|(items, rest)| Message::Give(items, rest)),
    ]
}

fn encoded(m: &M) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(&m.frame(), &mut bytes).expect("it encodes");
    bytes
}

proptest! {
    #[test]
    fn a_message_comes_back(m in message()) {
        let frame: Form<u64, Text> = ciborium::from_reader(encoded(&m).as_slice()).unwrap();
        prop_assert_eq!(M::read(frame), Some(m));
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

    /// Any bytes give a message or nothing.
    #[test]
    fn any_bytes_can_be_read(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        if let Ok(frame) = ciborium::from_reader::<Form<u64, Text>, _>(bytes.as_slice()) {
            M::read(frame);
        }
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
    let answer = |entries| {
        Frame::Answer(vec![Replied {
            range: some(2, 9),
            covers: Covers::Yes,
            holds: Holds::Entries(entries),
        }])
    };
    let text = |n: u64| (n, String::new());
    let ranks = |ranks| {
        Frame::Answer(vec![Replied {
            range: some(2, 9),
            covers: Covers::Yes,
            holds: Holds::Ranks(ranks),
        }])
    };
    for (frame, good) in [
        (compare(some(2, 9), vec![some(3, 4)]), true),
        (compare(some(2, 2), vec![]), false),
        (compare(some(2, 9), vec![some(3, 10)]), false),
        (compare(some(2, 9), vec![some(4, 4)]), false),
        (answer(vec![text(2), text(8)]), true),
        (answer(vec![text(8), text(2)]), false),
        (answer(vec![text(2), text(2)]), false),
        (answer(vec![text(9)]), false),
        (ranks(vec![(2, 7), (8, 1)]), true),
        (ranks(vec![(8, 7), (2, 1)]), false),
        (ranks(vec![(9, 7)]), false),
    ] {
        assert_eq!(M::read(frame.clone()).is_some(), good, "{frame:?}");
    }
}
