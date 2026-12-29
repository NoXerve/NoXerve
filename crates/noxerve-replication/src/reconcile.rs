//! Reconciliation: two copies of a replicated content find where they
//! differ and send only that, in pieces that each fit a frame.
//!
//! # The object
//!
//! Names form a chain ([`Name`]). A **content** gives finitely many names
//! an [`Item`], an element of a join-semilattice, so contents form the
//! product semilattice, joined name by name ([`Content`]). For a half-open
//! [`Range`] `R` of names, `x|R` is the content `x` restricted to `R`. Its
//! [`Digest`] `D(x|R)` is the number of its items, their encoded length,
//! and the XOR of a 128-bit hash of each.
//!
//! # The laws
//!
//! Each has a property test in `tests/laws/reconcile.rs`.
//!
//! - **A digest adds.** `D(x|R ∪ S) = D(x|R) + D(x|S)` for disjoint `R` and
//!   `S`: a homomorphism from finite sets of items under disjoint union. So
//!   it does not matter how a range was cut.
//! - **Equal digests.** `D(x|R) = D(y|R)` means `x|R = y|R`, except with a
//!   chance of 2⁻¹²⁸ for each comparison. This holds against chance, not
//!   against someone who chooses both the items and which copy misses them.
//! - **Pieces merge.** The pieces `x|R` of any cover of all names join to
//!   `x`, in any order and any number of times.
//! - **Covered.** A copy covers `R` once it took `x|R` from a copy that
//!   covers `R`; covered ranges join by union ([`Ranges`]), and the copy is
//!   **whole** once they are all names. The copy of the worker that founded
//!   the group is whole.
//! - **A doubt ends.** A copy may be in doubt of names it covers (see
//!   below): it may lack items there. This ends name by name, once it
//!   compared with a copy that covers the name without a doubt, whatever
//!   else either is in doubt of. One comparison speaks of up to
//!   [`Limits::parts`] ranges in doubt, as many as fit in a piece, and the
//!   next one with the same copy goes on after them. The program hears of the doubt once, and once of
//!   the end of all of it, however many others join or leave.
//! - **Both get the join.** A comparison of the copies `x` and `y`, while
//!   nobody writes to either, ends with `x ⊔ y` in both.
//! - **Each item crosses once.** If the items of every name form a chain
//!   and have ranks that weigh less than they do ([`Item::rank`]), such a
//!   comparison sends no item to a copy that holds it, or more, already.
//! - **Bounded.** A message weighs at most [`Limits::piece`], unless it
//!   carries one item, or the names of one range, that weighs more. One
//!   difference among `k` items is settled within `⌈log k⌉ + 1` questions,
//!   to the base [`Limits::parts`].
//!
//! An item may stay out of the digests ([`Item::counts`]): one that each
//! copy forgets when it likes. It still travels with a range that differs.
//!
//! # The exchange
//!
//! [`Reconciler`] is the state machine of one copy. It asks about ranges,
//! each with the digest of what it holds there, or with the items
//! themselves if they are few. The other copy answers with the items that
//! are lacking, or with the digests of the parts it cut the range into.
//! Where items have ranks, a few of them are named by rank instead of sent:
//! the answer then carries the items the asker lacks and names those it
//! holds more of, which the asker sends; or, to an asker that claimed a
//! digest, it names its own by rank, and the asker sends what it holds more
//! of and asks for the rest by its ranks of the names it was told. This
//! takes one crossing more than sending the items. What the asker holds
//! more of and can't fit in one message, it sends once it asks about the
//! range again. It never tells the other copy to ask for it, since that
//! would start a second exchange between the two over names that the first
//! still asks about, and an item could cross twice. An
//! **answer is a fact** about the copy that gave it: one that comes late,
//! twice or unasked does no harm, whatever the asker did since. Two kinds,
//! [`Body::Equal`] and [`Body::Lacks`], speak of what the asker claimed to
//! hold. They stay true while the asker runs, as a copy only grows, and not
//! beyond: an asker that started again may hold less.
//!
//! So whoever carries the messages keeps two promises. **No message crosses
//! from one start of a worker to the next**, neither one sent to the
//! earlier start nor one sent by it. And **a message is taken or its link
//! closes**: one that can't be decoded closes it, as does an answer that
//! makes no sense ([`Output::Broken`]), and what was asked on the link is
//! then asked again.
//!
//! A worker that joins holds nothing, and takes the content from several
//! **sources**, members that were listed as it was admitted: those whose
//! copy is whole first, then the others, each part in a drawn order so that
//! the load is shared, and it asks the first few that are up. A source that
//! does not cover a range itself yet keeps the question, says so, and
//! answers once it does. A worker waits for listed members only: of two
//! workers, the one listed for the other was admitted before it, so they
//! never wait in a circle. If none of the listed members is left, it takes
//! what every member of its view holds, and says that it **may lack**
//! something ([`Cover::MayLack`]): to its program, and to every copy that
//! takes those names from it. Ordinary comparisons end the doubt: one that
//! brought a copy to all that another holds, which is in no doubt there,
//! leaves the first in none either. So a member that was gone and returns
//! with its copy ends it in every copy, from one to the next.
//!
//! No doubt is not the same as nothing lost. A write that was made while a
//! member was away, and that only members now gone held, is missing from
//! the copy it returns with as from every other, and nobody can tell.

mod content;
mod machine;
mod message;
mod range;
mod wire;

#[cfg(test)]
mod tests;

use std::fmt::Debug;

pub use content::Content;
pub use machine::{Cause, Input, Output, Reconciler};
pub use message::{Ask, Body, Claim, Cover, Message, Reply};
pub use range::{Range, Ranges};
pub use wire::{Encoded, Frame};

/// A name in a content: an element of a chain, with the next one after it.
pub trait Name: Clone + Debug + Ord {
    /// The least name greater than this one; `None` if there is none.
    fn successor(&self) -> Option<Self>;

    /// About the bytes it takes in a message.
    fn weight(&self) -> u64;
}

impl Name for Vec<u8> {
    fn successor(&self) -> Option<Self> {
        Some([self.as_slice(), &[0]].concat())
    }

    fn weight(&self) -> u64 {
        self.len() as u64 + 5
    }
}

impl Name for u64 {
    fn successor(&self) -> Option<Self> {
        self.checked_add(1)
    }

    fn weight(&self) -> u64 {
        9
    }
}

/// What a content holds under a name: an element of a join-semilattice.
pub trait Item<N>: Clone + Debug + PartialEq {
    /// `self ⊔= other`. Returns whether `self` changed.
    fn join(&mut self, other: &Self) -> bool;

    /// A 128-bit hash of the name and of everything in which two items
    /// under it can differ: what it leaves out, no digest finds.
    fn hash128(&self, name: &N) -> u128;

    /// The bytes it takes in a message, its name included.
    fn weight(&self, name: &N) -> u64;

    /// Whether digests count it. An item that copies forget, each by its
    /// own count, stays out of them: else one that forgot it and one that
    /// did not would differ for ever.
    fn counts(&self) -> bool {
        true
    }

    /// Its place among the items a name can hold, if those form a chain:
    /// one is below another exactly when its rank is, and two are equal
    /// exactly when their ranks are. Where a comparison comes down to a few
    /// names, a copy then names its items by rank, and each item crosses
    /// only toward the copy that lacks it.
    fn rank(&self) -> Option<u128> {
        None
    }

    /// Whether its items have ranks: then [`Item::rank`] gives one for
    /// each, and copies name items by rank. Without it no copy does, and a
    /// message that names ranks is one that no copy sends.
    const RANKED: bool = false;
}

/// The digest of a range of a content: see the module documentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Digest {
    /// How many items it counts.
    pub count: u64,
    /// The bytes they take in messages.
    pub length: u64,
    /// The XOR of their hashes.
    pub hash: u128,
}

impl Digest {
    /// About the bytes a digest takes in a message.
    pub const WEIGHT: u64 = 24;

    /// The digest of one item.
    pub fn of<N, I: Item<N>>(name: &N, item: &I) -> Self {
        Self {
            count: 1,
            length: item.weight(name),
            hash: item.hash128(name),
        }
    }

    /// The digest of the union of two disjoint ranges.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            count: self.count.wrapping_add(other.count),
            length: self.length.wrapping_add(other.length),
            hash: self.hash ^ other.hash,
        }
    }

    /// The digest of a range without a part of it, whose digest `other` is.
    #[must_use]
    pub fn minus(self, other: Self) -> Self {
        Self {
            count: self.count.wrapping_sub(other.count),
            length: self.length.wrapping_sub(other.length),
            hash: self.hash ^ other.hash,
        }
    }
}

/// The sizes of an exchange. All copies of a content may use their own, up
/// to [`Limits::MOST`]: a copy keeps to its own in what it asks and sends,
/// and reads what others send against [`Limits::MOST`], which the protocol
/// fixes for every copy alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// Into how many parts a range is cut at most, and how many ranges a
    /// question names; at least 2.
    pub parts: usize,
    /// Up to this weight, items go out in place of their digest.
    pub eager: u64,
    /// What a message weighs at most.
    pub piece: u64,
    /// How many sources a joining worker asks at a time.
    pub sources: usize,
    /// How many ranges a copy keeps for one asker, to answer once it covers
    /// them. Above that it keeps one range that spans them all: the asker
    /// then hears more than it asked for, and misses nothing. It bounds too
    /// the ranges it compares with one copy, or waits to, that the checks
    /// of that copy's gifts add, which it holds back beyond it, joining them
    /// only when a gift brings checks beyond what it lent.
    pub kept: usize,
}

impl Limits {
    /// The most that any copy's limits are, fixed by the protocol
    /// (protocol.md, section 9.5): what a message holds is read against
    /// these, whatever the reader's own limits.
    pub const MOST: Self = Self {
        parts: 64,
        eager: 64 * 1024,
        piece: 64 * 1024,
        sources: 64,
        kept: 64,
    };

    /// These limits, within what the protocol allows: at least 2 parts, and
    /// none above [`Limits::MOST`].
    #[must_use]
    pub fn bounded(self) -> Self {
        let most = Self::MOST;
        Self {
            parts: self.parts.clamp(2, most.parts),
            eager: self.eager.min(most.eager),
            piece: self.piece.min(most.piece),
            sources: self.sources.clamp(1, most.sources),
            kept: self.kept.min(most.kept),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            parts: 32,
            eager: 2 * 1024,
            piece: 64 * 1024,
            sources: 8,
            kept: 32,
        }
    }
}
