//! Open tenures: epochs that may still be held, as a voter knows them that
//! has no vote of its own for them.
//!
//! A voter that takes in a moved set, or that recovers, learns the newest
//! epoch from others, and votes only above it. Some lifetime may hold that
//! epoch, or one a little older, and the voter cannot tell which: the
//! voters it heard name several, and others were not heard. So it keeps
//! each **tenure** that may be held, an epoch and the lifetime it was
//! granted to ([`may_be_held`]), and:
//!
//! - it grants nothing while the lifetime of one of them is not over and has
//!   not released it, as if it had granted each itself;
//! - it confirms one only to a holder that shows the certificate, which
//!   proves that a quorum granted it. The proof ends every open tenure of
//!   that epoch and of older ones but that one;
//! - it signs a vote for it only if its store shows that it never voted for
//!   anyone else in that epoch: its newest vote is older, or is that one.
//!   If not, it answers yes without a vote
//!   ([`HoldReply::Confirmed`](super::HoldReply::Confirmed)), so that no
//!   voter ever signs two votes for one epoch. One that lost its state and
//!   recovered signs no epoch up to the newest it read.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::{Holder, VoterDurable};
use crate::{Incarnation, Stamp};

/// An epoch, and the lifetime it was granted to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tenure {
    /// The epoch.
    pub token: Stamp,
    /// The lifetime.
    pub holder: Holder,
}

/// A tenure that may not have ended, kept by a voter that did not grant it,
/// or does not know whether it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpenTenure {
    /// The tenure.
    pub tenure: Tenure,
    /// The voter saw its certificate: a quorum granted it.
    pub proven: bool,
    /// The voter knows that it never voted for another lifetime in this
    /// epoch, so it may sign a vote for it.
    pub signs: bool,
}

/// What one voter says of the newest epochs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Word<'a> {
    /// Its newest vote.
    pub(super) vote: Option<Tenure>,
    /// The holder released that one.
    pub(super) released: bool,
    /// The open tenures it keeps.
    pub(super) open: &'a [Tenure],
}

/// The tenures that may still be held on a set with quorums of `quorum`
/// voters, by what some of its voters say while `missing` others say
/// nothing: each that a quorum may have granted, counting every missing
/// voter, and that no voter saw released. Newest first.
///
/// A tenure is left out only on evidence that it ended: a voter saw it
/// released, it no longer may have had a quorum, or its holder's start
/// ended, as a newer start of the same worker is named. Of one start, only
/// the newest epoch is kept, as a start holds one epoch at a time. A newer
/// epoch alone never ends one: a newer epoch that a quorum never granted
/// leaves the holder of an older one holding, and its voters must say so.
/// So the list holds at most one tenure for each start that got a vote and
/// is not known to have ended: the contenders still alive, however many
/// voters the set has.
pub(super) fn may_be_held(words: &[Word<'_>], missing: usize, quorum: usize) -> Vec<Tenure> {
    let mut named: BTreeMap<Tenure, usize> = BTreeMap::new();
    let mut over: BTreeSet<Tenure> = BTreeSet::new();
    for w in words {
        let mut all: BTreeSet<Tenure> = w.open.iter().copied().collect();
        match w.vote {
            Some(t) if w.released => {
                over.insert(t);
            }
            Some(t) => {
                all.insert(t);
            }
            None => {}
        }
        for t in all {
            *named.entry(t).or_default() += 1;
        }
    }
    // The newest start named of each worker: an older one has ended.
    let mut starts: BTreeMap<WorkerId, Incarnation> = BTreeMap::new();
    for t in named.keys().chain(&over) {
        let newest = starts.entry(t.holder.worker).or_default();
        *newest = (*newest).max(t.holder.incarnation);
    }
    let ended = |t: &Tenure| starts[&t.holder.worker] > t.holder.incarnation;
    let may = |(t, n): (Tenure, usize)| (n + missing >= quorum && !over.contains(&t)).then_some(t);
    let mut kept: BTreeSet<Holder> = BTreeSet::new();
    (named.into_iter().rev().filter_map(may))
        .filter(|t| !ended(t) && kept.insert(t.holder))
        .collect()
}

impl VoterDurable {
    /// The voter's newest vote.
    pub fn vote(&self) -> Option<Tenure> {
        self.holder.map(|holder| Tenure {
            token: self.highest,
            holder,
        })
    }

    /// The open tenures, without what the voter may do with them.
    pub fn open_tenures(&self) -> Vec<Tenure> {
        self.open.iter().map(|o| o.tenure).collect()
    }

    /// The voter's state once it takes in that the epochs up to `floor` may
    /// be granted already, and those of `held` be held: it votes above both
    /// `floor` and its own newest from then on. Its own vote for an older
    /// epoch than `floor` is one of `held`, or nobody holds it.
    pub(super) fn raised(&self, floor: Stamp, held: &[Tenure]) -> VoterDurable {
        let own = self.vote();
        let keeps = self.highest >= floor;
        let open = held
            .iter()
            .filter(|&&t| !(keeps && own == Some(t)))
            .map(|&tenure| {
                let known = self.open.iter().find(|o| o.tenure == tenure).copied();
                known.unwrap_or(OpenTenure {
                    tenure,
                    proven: false,
                    signs: tenure.token > self.highest || own == Some(tenure),
                })
            })
            .collect();
        match keeps {
            true => VoterDurable {
                open,
                ..self.clone()
            },
            false => VoterDurable {
                highest: floor,
                holder: None,
                released: true,
                version: self.version,
                open,
            },
        }
    }
}
