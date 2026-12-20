//! What two copies say to each other, and what it weighs.

use super::{Digest, Item, Name, Range};

/// What an asker says it holds in a range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Claim<N, I> {
    /// Items with this digest.
    Digest(Digest),
    /// Exactly these.
    Items(Vec<(N, I)>),
    /// Items of exactly these ranks ([`Item::rank`]).
    Ranks(Vec<(N, u128)>),
    /// Of these names alone, items of these ranks, or none; nothing is
    /// claimed of the rest of the range. It follows an answer that named
    /// ranks, for the names it named.
    Named(Vec<(N, Option<u128>)>),
}

/// A question about one range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ask<N, I> {
    /// The range.
    pub range: Range<N>,
    /// What the asker holds there.
    pub claim: Claim<N, I>,
    /// The asker wants to cover the range, so only a copy that covers it
    /// can answer.
    pub cover: bool,
}

/// What a copy says about a range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Body<N, I> {
    /// It holds what the asker claimed.
    Equal,
    /// It holds exactly these items.
    Items(Vec<(N, I)>),
    /// These items are all that the asker's claim lacks.
    Lacks(Vec<(N, I)>),
    /// It holds items of exactly these ranks ([`Item::rank`]).
    Ranks(Vec<(N, u128)>),
    /// These items are all that the asker's claim of ranks lacks, and the
    /// asker holds more than this copy under these names: it sends them.
    /// Last, the digest of all items of the names it speaks of but these,
    /// those that digests leave out included: once the asker took the
    /// items, it holds the same there, unless items of equal rank differ.
    Ranked(Vec<(N, I)>, Vec<N>, Digest),
    /// The digests of the parts of the range, in order. Each part starts at
    /// its name and ends at the next one's; the first starts where the
    /// range does, whatever its name.
    Parts(Vec<(Option<N>, Digest)>),
    /// It does not cover the range. It keeps the question, and answers once
    /// it does.
    Later,
}

/// Whether a copy covers a range. Ordered from the least to the most that
/// it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cover {
    /// It does not, or not all of it.
    No,
    /// It does, but every member it could have taken some of it from was
    /// gone, or said this itself: it may lack items that the group held.
    /// A copy that takes the range from it may lack them too. This ends
    /// once it holds all that a copy holds which answers `Yes`.
    MayLack,
    /// It does, and knows of nothing that it may lack. A write that only
    /// members held which are gone may be missing all the same, if the copy
    /// that ended a doubt was away when it was made.
    Yes,
}

/// An answer about one range: a fact about the copy that gives it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reply<N, I> {
    /// The range, or a part of the one asked about.
    pub range: Range<N>,
    /// What the copy says about it.
    pub body: Body<N, I>,
    /// Whether the copy covers the range.
    pub covers: Cover,
}

/// A message between two copies of a content.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Message<N, I> {
    /// Asks whether the receiver holds in this range what has this digest.
    /// If it does, it answers so, with whether it covers the range, and if
    /// it does not cover it without a doubt, the names it is sure of among
    /// the ranges here that the sender does not cover, or may lack items of.
    /// At most [`Limits::parts`](super::Limits::parts) of them, and what
    /// fits in a piece, but none only if it is sure of the whole range.
    Compare(Range<N>, Digest, Vec<Range<N>>),
    /// Questions. An asker has one under way with each copy.
    Question(Vec<Ask<N, I>>),
    /// Answers.
    Answer(Vec<Reply<N, I>>),
    /// Items the receiver lacks; a range in which the sender holds more of
    /// them than it sent, which the receiver compares; and ranges, in order
    /// and apart, with the digest of what the sender holds there, those
    /// items that digests leave out included: once the receiver took the
    /// items, it holds the same there, unless items of equal rank differ,
    /// and it compares those ranges as well.
    Give(Vec<(N, I)>, Option<Range<N>>, Vec<(Range<N>, Digest)>),
}

/// The weight of one range's frame within a message, beside its names.
pub(super) const ENTRY: u64 = 4;

/// About the bytes a rank takes, beside its name: up to 128 bits.
pub(super) const RANK: u64 = 19;

/// About the bytes that `ranks` take.
pub(super) fn weight_of_ranks<N: Name>(ranks: &[(N, u128)]) -> u64 {
    ranks.iter().map(|(n, _)| n.weight() + RANK).sum()
}

/// About the bytes that `named` take.
pub(super) fn weight_of_named<N: Name>(named: &[(N, Option<u128>)]) -> u64 {
    named
        .iter()
        .map(|(n, r)| n.weight() + if r.is_some() { RANK } else { 1 })
        .sum()
}

/// The least that an answer about `range` takes: its digest.
pub(super) fn least<N: Name>(range: &Range<N>) -> u64 {
    2 * (ENTRY + range.weight()) + Digest::WEIGHT
}

pub(super) fn weight_of<N: Name, I: Item<N>>(items: &[(N, I)]) -> u64 {
    items.iter().map(|(n, i)| i.weight(n)).sum()
}

impl<N: Name, I: Item<N>> Body<N, I> {
    pub(super) fn weight(&self) -> u64 {
        match self {
            Body::Equal | Body::Later => 0,
            Body::Items(items) | Body::Lacks(items) => weight_of(items),
            Body::Ranks(ranks) => weight_of_ranks(ranks),
            Body::Ranked(items, wants, _) => {
                weight_of(items) + wants.iter().map(Name::weight).sum::<u64>() + Digest::WEIGHT
            }
            Body::Parts(parts) => parts
                .iter()
                .map(|(from, _)| from.as_ref().map_or(1, Name::weight) + Digest::WEIGHT)
                .sum(),
        }
    }
}

impl<N: Name, I: Item<N>> Message<N, I> {
    /// About the bytes it takes in a frame.
    pub fn weight(&self) -> u64 {
        match self {
            Message::Compare(range, _, unsure) => {
                let unsure: u64 = unsure.iter().map(Range::weight).sum();
                ENTRY + range.weight() + Digest::WEIGHT + unsure
            }
            Message::Question(asks) => asks
                .iter()
                .map(|a| {
                    let claim = match &a.claim {
                        Claim::Digest(_) => Digest::WEIGHT,
                        Claim::Items(items) => weight_of(items),
                        Claim::Ranks(ranks) => weight_of_ranks(ranks),
                        Claim::Named(named) => weight_of_named(named),
                    };
                    ENTRY + a.range.weight() + claim
                })
                .sum(),
            Message::Answer(replies) => replies
                .iter()
                .map(|r| ENTRY + r.range.weight() + r.body.weight())
                .sum(),
            Message::Give(items, rest, checks) => {
                let checks: u64 = checks
                    .iter()
                    .map(|(r, _)| ENTRY + r.weight() + Digest::WEIGHT)
                    .sum();
                ENTRY + weight_of(items) + rest.as_ref().map_or(1, Range::weight) + checks
            }
        }
    }
}
