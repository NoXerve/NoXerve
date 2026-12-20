//! The form that a message between two copies has in a frame, for any
//! content whose names and items have one ([`Encoded`]).
//!
//! Reading gives a message or nothing. It gives nothing for a message that
//! no copy sends, whatever its own limits, which are at most
//! [`Limits::MOST`]:
//!
//! - one with an empty range, or with no question, answer or item at all;
//! - one with items or ranks out of order, twice, or outside the range they
//!   are about;
//! - a comparison whose ranges in doubt are out of order, overlap, lie
//!   outside the range compared, or are more than one message names;
//! - a question of more ranges than [`Limits::MOST`] parts, or an answer cut
//!   into none or more;
//! - a gift whose checked ranges are out of order, overlap, or are more;
//! - ranks of items that have none ([`Item::RANKED`]).
//!
//! Bytes are read only if they are the bytes that the message they give
//! encodes to ([`Message::decode`]): each message has one form, the
//! deterministic encoding of RFC 8949, section 4.2.1 (protocol.md, section
//! 9.5). Who reads such a message closes the link it came on, as for bytes
//! that don't decode. The range that a gift says the sender holds more of
//! is any it likes: the receiver compares it with the sender's, as one
//! comparison that waits, which costs the sender as much as the receiver.
//!
//! A range is an array of its two bounds, `null` for none. A rank is an
//! array of a name and an unsigned integer. A digest is one
//! byte string: the count and the length in 8 bytes each and the hash in
//! 16, most significant byte first. The fields of each map are declared in
//! the order of their keys' encodings, as the deterministic encoding sorts
//! them: shorter keys first, then by their bytes.

use serde::de::{DeserializeOwned, Deserializer, Error, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

use super::message::{Ask, Body, Claim, Cover, ENTRY, Message, Reply};
use super::{Digest, Item, Limits, Name, Range};

/// An item whose names and which itself have a form in a frame.
pub trait Encoded<N>: Item<N> {
    /// The form of a name.
    type Name: Clone;
    /// The form of a name with its item.
    type Entry;

    /// The form of `name`.
    fn name(name: &N) -> Self::Name;

    /// The form of `name` and this item.
    fn entry(&self, name: &N) -> Self::Entry;

    /// The name that `form` stands for, if any.
    fn read_name(form: Self::Name) -> Option<N>;

    /// The name and the item that `form` stands for, if any.
    fn read_entry(form: Self::Entry) -> Option<(N, Self)>;
}

/// The two bounds of a range.
type Span<N> = (Option<N>, Option<N>);

/// A message in a frame, with names of the form `N` and entries of the form
/// `E`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum Frame<N, E> {
    /// [`Message::Compare`].
    Compare {
        /// The range compared.
        range: Span<N>,
        /// The digest of what the sender holds there.
        digest: Sum,
        /// Ranges that the sender is in doubt of.
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        doubts: Vec<Span<N>>,
    },
    /// [`Message::Question`].
    Question(Vec<Asked<N, E>>),
    /// [`Message::Answer`].
    Answer(Vec<Replied<N, E>>),
    /// [`Message::Give`].
    Give {
        /// Where the sender holds more of it.
        #[serde(default = "none", skip_serializing_if = "Option::is_none")]
        rest: Option<Span<N>>,
        /// Ranges with the digest of what the sender holds there.
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        checks: Vec<(Span<N>, Sum)>,
        /// What the receiver lacks.
        entries: Vec<E>,
    },
}

fn none<T>() -> Option<T> {
    None
}

/// The form of an [`Ask`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Asked<N, E> {
    claim: Claimed<N, E>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cover: bool,
    range: Span<N>,
}

/// The form of a [`Claim`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Claimed<N, E> {
    /// [`Claim::Digest`].
    Digest(Sum),
    /// [`Claim::Items`].
    Entries(Vec<E>),
    /// [`Claim::Ranks`].
    Ranks(Vec<(N, u128)>),
    /// [`Claim::Named`].
    Named(Vec<(N, Option<u128>)>),
}

/// The form of a [`Reply`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Replied<N, E> {
    holds: Holds<N, E>,
    range: Span<N>,
    covers: Covers,
}

/// The form of a [`Cover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Covers {
    No,
    MayLack,
    Yes,
}

/// The form of a [`Body`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Holds<N, E> {
    Equal,
    Entries(Vec<E>),
    Lacks(Vec<E>),
    Ranks(Vec<(N, u128)>),
    Ranked(Vec<E>, Vec<N>, Sum),
    Parts(Vec<(Option<N>, Sum)>),
    Later,
}

/// The form of a [`Digest`]: 32 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sum([u8; 32]);

impl From<Digest> for Sum {
    fn from(d: Digest) -> Self {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&d.count.to_be_bytes());
        bytes[8..16].copy_from_slice(&d.length.to_be_bytes());
        bytes[16..].copy_from_slice(&d.hash.to_be_bytes());
        Self(bytes)
    }
}

impl From<Sum> for Digest {
    fn from(Sum(bytes): Sum) -> Self {
        let all = u128::from_be_bytes(bytes[..16].try_into().expect("16 bytes"));
        Self {
            count: (all >> 64) as u64,
            length: all as u64,
            hash: u128::from_be_bytes(bytes[16..].try_into().expect("16 bytes")),
        }
    }
}

impl Serialize for Sum {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sum {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Bytes;
        impl Visitor<'_> for Bytes {
            type Value = Sum;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a byte string of 32 bytes")
            }

            fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Sum, E> {
                let bytes = v
                    .try_into()
                    .map_err(|_| E::invalid_length(v.len(), &self))?;
                Ok(Sum(bytes))
            }
        }
        d.deserialize_bytes(Bytes)
    }
}

type Form<N, I> = Frame<<I as Encoded<N>>::Name, <I as Encoded<N>>::Entry>;

impl<N: Name, I: Encoded<N>> Message<N, I> {
    /// Its form in a frame.
    pub fn frame(&self) -> Form<N, I> {
        match self {
            Self::Compare(range, digest, unsure) => Frame::Compare {
                range: span::<N, I>(range),
                digest: (*digest).into(),
                doubts: unsure.iter().map(span::<N, I>).collect(),
            },
            Self::Question(asks) => Frame::Question(
                asks.iter()
                    .map(|a| Asked {
                        range: span::<N, I>(&a.range),
                        claim: match &a.claim {
                            Claim::Digest(d) => Claimed::Digest((*d).into()),
                            Claim::Items(items) => Claimed::Entries(entries(items)),
                            Claim::Ranks(ranks) => Claimed::Ranks(rank_forms::<N, I>(ranks)),
                            Claim::Named(named) => Claimed::Named(
                                named.iter().map(|(n, r)| (I::name(n), *r)).collect(),
                            ),
                        },
                        cover: a.cover,
                    })
                    .collect(),
            ),
            Self::Answer(replies) => Frame::Answer(
                replies
                    .iter()
                    .map(|r| Replied {
                        range: span::<N, I>(&r.range),
                        covers: match r.covers {
                            Cover::No => Covers::No,
                            Cover::MayLack => Covers::MayLack,
                            Cover::Yes => Covers::Yes,
                        },
                        holds: holds(&r.body),
                    })
                    .collect(),
            ),
            Self::Give(items, rest, checks) => Frame::Give {
                rest: rest.as_ref().map(span::<N, I>),
                checks: checks
                    .iter()
                    .map(|(r, d)| (span::<N, I>(r), (*d).into()))
                    .collect(),
                entries: entries(items),
            },
        }
    }

    /// The message that `frame` stands for; nothing if no copy sends it.
    pub fn read(frame: Form<N, I>) -> Option<Self> {
        let limits = Limits::MOST;
        let ranked = || I::RANKED.then_some(());
        Some(match frame {
            Frame::Compare {
                range,
                digest,
                doubts,
            } => {
                let range = read_span::<N, I>(range)?;
                let unsure: Vec<_> = doubts
                    .into_iter()
                    .map(read_span::<N, I>)
                    .collect::<Option<_>>()?;
                // As many as one message names: at most `parts`, and what
                // fits beside the range and its digest, or one.
                let room = limits
                    .piece
                    .saturating_sub(ENTRY + range.weight() + Digest::WEIGHT);
                let weight: u64 = unsure.iter().map(Range::weight).sum();
                let named = unsure.len() <= limits.parts && (unsure.len() <= 1 || weight <= room);
                let within = unsure.iter().all(|u| range.covers(u));
                (named && within && apart(&unsure)).then_some(())?;
                Self::Compare(range, digest.into(), unsure)
            }
            Frame::Question(asks) => {
                (!asks.is_empty() && asks.len() <= limits.parts).then_some(())?;
                let read = |a: Asked<_, _>| {
                    let range = read_span::<N, I>(a.range)?;
                    let claim = match a.claim {
                        Claimed::Digest(d) => Claim::Digest(d.into()),
                        Claimed::Entries(e) => Claim::Items(read_entries(e, Some(&range))?),
                        Claimed::Ranks(r) => {
                            ranked()?;
                            Claim::Ranks(read_ranks::<N, I, _>(r, &range)?)
                        }
                        Claimed::Named(named) => {
                            ranked()?;
                            Claim::Named(read_ranks::<N, I, _>(named, &range)?)
                        }
                    };
                    let cover = a.cover;
                    Some(Ask {
                        range,
                        claim,
                        cover,
                    })
                };
                Self::Question(asks.into_iter().map(read).collect::<Option<_>>()?)
            }
            Frame::Answer(replies) => {
                (!replies.is_empty()).then_some(())?;
                let read = |r: Replied<_, _>| {
                    let range = read_span::<N, I>(r.range)?;
                    let body = match r.holds {
                        Holds::Equal => Body::Equal,
                        Holds::Entries(e) => Body::Items(read_entries(e, Some(&range))?),
                        Holds::Lacks(e) => Body::Lacks(read_entries(e, Some(&range))?),
                        Holds::Ranks(r) => {
                            ranked()?;
                            Body::Ranks(read_ranks::<N, I, _>(r, &range)?)
                        }
                        Holds::Ranked(e, wants, check) => {
                            ranked()?;
                            let lacks = read_entries(e, Some(&range))?;
                            let wants: Vec<_> = wants.into_iter().map(|n| (n, ())).collect();
                            let wants = read_ranks::<N, I, _>(wants, &range)?;
                            let wants = wants.into_iter().map(|(n, _)| n).collect();
                            Body::Ranked(lacks, wants, check.into())
                        }
                        // Whether they are in order is for the copy to say:
                        // it knows what it asked.
                        Holds::Parts(parts) => {
                            (!parts.is_empty() && parts.len() <= limits.parts).then_some(())?;
                            Body::Parts(
                                parts
                                    .into_iter()
                                    .map(|(from, d)| Some((read_bound::<N, I>(from)?, d.into())))
                                    .collect::<Option<_>>()?,
                            )
                        }
                        Holds::Later => Body::Later,
                    };
                    let covers = match r.covers {
                        Covers::No => Cover::No,
                        Covers::MayLack => Cover::MayLack,
                        Covers::Yes => Cover::Yes,
                    };
                    Some(Reply {
                        range,
                        body,
                        covers,
                    })
                };
                Self::Answer(replies.into_iter().map(read).collect::<Option<_>>()?)
            }
            Frame::Give {
                rest,
                checks,
                entries,
            } => {
                let something = !entries.is_empty() || rest.is_some() || !checks.is_empty();
                (something && checks.len() <= limits.parts).then_some(())?;
                let checks: Vec<(Range<N>, Digest)> = checks
                    .into_iter()
                    .map(|(r, d)| Some((read_span::<N, I>(r)?, d.into())))
                    .collect::<Option<_>>()?;
                let ranges: Vec<Range<N>> = checks.iter().map(|(r, _)| r.clone()).collect();
                apart(&ranges).then_some(())?;
                Self::Give(
                    read_entries(entries, Some(&Range::all()))?,
                    match rest {
                        Some(rest) => Some(read_span::<N, I>(rest)?),
                        None => None,
                    },
                    checks,
                )
            }
        })
    }
}

impl<N: Name, I: Encoded<N>> Message<N, I>
where
    I::Name: Serialize + DeserializeOwned,
    I::Entry: Serialize + DeserializeOwned,
{
    /// Its bytes: the CBOR of its form.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        ciborium::into_writer(&self.frame(), &mut bytes).expect("a form encodes");
        bytes
    }

    /// The message that `bytes` stand for: nothing if they don't decode, if
    /// no copy sends it ([`Message::read`]), or if they are not the bytes
    /// that it encodes to.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let frame: Form<N, I> = ciborium::from_reader(bytes).ok()?;
        let message = Self::read(frame)?;
        (message.encode() == bytes).then_some(message)
    }
}

/// Whether ranges are in order, and none overlaps the next.
fn apart<N: Name>(ranges: &[Range<N>]) -> bool {
    ranges.windows(2).all(|w| match (&w[0].to, &w[1].from) {
        (Some(to), Some(from)) => to <= from,
        _ => false,
    })
}

fn span<N: Name, I: Encoded<N>>(r: &Range<N>) -> Span<I::Name> {
    (r.from.as_ref().map(I::name), r.to.as_ref().map(I::name))
}

fn entries<N: Name, I: Encoded<N>>(items: &[(N, I)]) -> Vec<I::Entry> {
    items.iter().map(|(n, i)| i.entry(n)).collect()
}

fn holds<N: Name, I: Encoded<N>>(body: &Body<N, I>) -> Holds<I::Name, I::Entry> {
    match body {
        Body::Equal => Holds::Equal,
        Body::Items(items) => Holds::Entries(entries(items)),
        Body::Lacks(items) => Holds::Lacks(entries(items)),
        Body::Ranks(ranks) => Holds::Ranks(rank_forms::<N, I>(ranks)),
        Body::Ranked(items, wants, check) => Holds::Ranked(
            entries(items),
            wants.iter().map(I::name).collect(),
            (*check).into(),
        ),
        Body::Parts(parts) => {
            let part = |(from, d): &(Option<N>, Digest)| (from.as_ref().map(I::name), (*d).into());
            Holds::Parts(parts.iter().map(part).collect())
        }
        Body::Later => Holds::Later,
    }
}

fn rank_forms<N: Name, I: Encoded<N>>(ranks: &[(N, u128)]) -> Vec<(I::Name, u128)> {
    ranks.iter().map(|(n, r)| (I::name(n), *r)).collect()
}

/// Names with ranks, in order and within `range`.
fn read_ranks<N: Name, I: Encoded<N>, R>(
    forms: Vec<(I::Name, R)>,
    range: &Range<N>,
) -> Option<Vec<(N, R)>> {
    let ranks: Vec<(N, R)> = forms
        .into_iter()
        .map(|(n, r)| Some((I::read_name(n)?, r)))
        .collect::<Option<_>>()?;
    let placed =
        ranks.iter().all(|(n, _)| range.contains(n)) && ranks.is_sorted_by(|a, b| a.0 < b.0);
    placed.then_some(ranks)
}

/// A bound: nothing if its name can't be read, and no bound if it has none.
#[allow(
    clippy::option_option,
    reason = "no bound is not the same as a bad one"
)]
fn read_bound<N: Name, I: Encoded<N>>(form: Option<I::Name>) -> Option<Option<N>> {
    match form {
        Some(name) => I::read_name(name).map(Some),
        None => Some(None),
    }
}

fn read_span<N: Name, I: Encoded<N>>((from, to): Span<I::Name>) -> Option<Range<N>> {
    let range = Range::new(read_bound::<N, I>(from)?, read_bound::<N, I>(to)?);
    (!range.is_empty()).then_some(range)
}

/// The entries. If they are all that a copy says of `within`, they are in
/// order and lie there.
fn read_entries<N: Name, I: Encoded<N>>(
    forms: Vec<I::Entry>,
    within: Option<&Range<N>>,
) -> Option<Vec<(N, I)>> {
    let items: Vec<(N, I)> = forms
        .into_iter()
        .map(I::read_entry)
        .collect::<Option<_>>()?;
    let placed = within.is_none_or(|range| {
        items.iter().all(|(n, _)| range.contains(n)) && items.is_sorted_by(|a, b| a.0 < b.0)
    });
    placed.then_some(items)
}

#[cfg(test)]
mod tests;
