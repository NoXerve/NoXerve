//! How a copy answers a question: what it holds that the asker lacks, and
//! the answers that fit one message.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::{Output, Reconciler};
use crate::reconcile::message::{
    Ask, Body, Claim, Cover, ENTRY, Message, RANK, Reply, least, weight_of, weight_of_named,
    weight_of_ranks,
};
use crate::reconcile::{Digest, Item, Name, Range};

/// A range to answer about, with the asker's claim if it is known.
pub(super) type Asked<'a, N, I> = (Range<N>, Option<&'a Claim<N, I>>);

/// Whether `item` is news to a copy that holds an item of rank `theirs`
/// under its name, or none.
pub(super) fn above<I: Item<N>, N>(item: &I, theirs: Option<&u128>) -> bool {
    theirs.is_none_or(|r| item.rank().is_none_or(|mine| mine > *r))
}

impl<N: Name, I: Item<N>> Reconciler<N, I> {
    /// The ranks of what it holds in `range`, if its items have ranks
    /// ([`Item::RANKED`]) and the ranks take fewer bytes than the items.
    pub(super) fn ranks(&self, range: &Range<N>) -> Option<Vec<(N, u128)>> {
        if !I::RANKED {
            return None;
        }
        let mut ranks = Vec::new();
        let (mut named, mut whole) = (0, 0);
        for (name, item) in self.content.iter(range) {
            ranks.push((name.clone(), item.rank()?));
            named += name.weight() + RANK;
            whole += item.weight(name);
        }
        (named < whole).then_some(ranks)
    }

    /// What it holds in `range` that is `news` to the other copy: all of
    /// it, or what fits in `room`, at least one item, and the first name
    /// left out.
    pub(super) fn newer(
        &self,
        range: &Range<N>,
        room: u64,
        news: impl Fn(&N, &I) -> bool,
    ) -> (Vec<(N, I)>, Option<N>) {
        let mut lacks = Vec::new();
        let mut weight = 0;
        for (name, item) in self.content.iter(range) {
            if !news(name, item) {
                continue;
            }
            weight += item.weight(name);
            if weight > room && !lacks.is_empty() {
                return (lacks, Some(name.clone()));
            }
            lacks.push((name.clone(), item.clone()));
        }
        (lacks, None)
    }

    /// What it holds in `range` that `theirs` lacks, as [`Self::newer`].
    pub(super) fn lacks(
        &self,
        range: &Range<N>,
        theirs: &[(N, I)],
        room: u64,
    ) -> (Vec<(N, I)>, Option<N>) {
        let theirs: BTreeMap<&N, &I> = theirs.iter().map(|(n, i)| (n, i)).collect();
        self.newer(range, room, |name, item| {
            theirs.get(name).is_none_or(|t| (*t).clone().join(item))
        })
    }

    /// The answer about `range` to an asker that claims `claim`, in `room`
    /// bytes, by rank only if `by_rank`. The first of an answer takes what
    /// it needs for one item, so that every question is answered in some
    /// part.
    fn body(
        &self,
        range: &Range<N>,
        claim: Option<&Claim<N, I>>,
        room: u64,
        first: bool,
        by_rank: bool,
    ) -> Body<N, I> {
        let digest = self.content.digest(range);
        let (held, weight) = self.content.size(range);
        let small = (held <= 1 || weight <= self.limits.eager) && (first || weight <= room);
        match claim {
            Some(Claim::Digest(theirs)) if *theirs == digest => return Body::Equal,
            Some(Claim::Items(theirs)) => {
                let (lacks, left) = self.lacks(range, theirs, room);
                if left.is_none() && (first || weight_of(&lacks) <= room) {
                    return Body::Lacks(lacks);
                }
            }
            Some(Claim::Ranks(theirs)) => {
                let ranks: BTreeMap<&N, &u128> = theirs.iter().map(|(n, r)| (n, r)).collect();
                let (lacks, left) = self.newer(range, room, |name, item| {
                    above(item, ranks.get(name).copied())
                });
                // The names under which the asker holds more.
                let wants: Vec<N> = theirs
                    .iter()
                    .filter(|(name, rank)| {
                        range.contains(name)
                            && self
                                .content
                                .get(name)
                                .is_none_or(|mine| mine.rank().is_none_or(|m| m < *rank))
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                let weight = weight_of(&lacks) + wants.iter().map(Name::weight).sum::<u64>();
                if left.is_none() && (first || weight <= room) {
                    let wanted: BTreeSet<&N> = wants.iter().collect();
                    let check = self.check_range(range, &wanted);
                    return Body::Ranked(lacks, wants, check);
                }
            }
            Some(Claim::Named(theirs)) => {
                let mut lacks = Vec::new();
                let mut wants = Vec::new();
                for (name, rank) in theirs.iter().filter(|(n, _)| range.contains(n)) {
                    match self.content.get(name) {
                        Some(mine) if above(mine, rank.as_ref()) => {
                            lacks.push((name.clone(), mine.clone()));
                        }
                        Some(mine) if mine.rank() == *rank => {}
                        _ if rank.is_some() => wants.push(name.clone()),
                        _ => {}
                    }
                }
                let weight = weight_of(&lacks) + wants.iter().map(Name::weight).sum::<u64>();
                if first || weight <= room {
                    let named = theirs.iter().map(|(n, _)| n);
                    let check =
                        self.check(named.filter(|n| range.contains(n) && !wants.contains(n)));
                    return Body::Ranked(lacks, wants, check);
                }
            }
            _ if small => {
                // An asker that holds something here hears what this copy
                // holds by rank, if it can: then it takes only what it
                // lacks, and sends only what this copy lacks.
                let holds = matches!(claim, Some(Claim::Digest(d)) if *d != Digest::default());
                if holds
                    && by_rank
                    && let Some(ranks) = self.ranks(range)
                {
                    return Body::Ranks(ranks);
                }
                let items = self.content.iter(range);
                return Body::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect());
            }
            _ => {}
        }
        let mut parts = self.limits.parts;
        loop {
            let cut = self.content.cut(range, parts);
            let cut = Body::Parts(cut.into_iter().map(|(r, d)| (r.from, d)).collect());
            if cut.weight() <= room || (first && parts == 2) {
                return cut;
            }
            if parts == 2 {
                // Asked again, this range comes first.
                return Body::Parts(vec![(range.from.clone(), digest)]);
            }
            parts = (parts / 2).max(2);
        }
    }

    /// The answers about `asked`, which fit one message, at most `by_rank`
    /// of them by rank.
    pub(super) fn replies(
        &self,
        asked: Vec<Asked<'_, N, I>>,
        later: Vec<Range<N>>,
        mut by_rank: usize,
    ) -> Vec<Reply<N, I>> {
        // Each answer has room for at least a digest.
        let frame = |r: &Range<N>| ENTRY + r.weight();
        let mut reserved: u64 =
            asked.iter().map(|(r, _)| least(r)).sum::<u64>() + later.iter().map(frame).sum::<u64>();
        let mut used = 0;
        let mut replies = Vec::with_capacity(asked.len() + later.len());
        for (range, claim) in asked {
            reserved -= least(&range);
            let taken = used + reserved + frame(&range);
            let room = self.limits.piece.saturating_sub(taken);
            let body = self.body(&range, claim, room, replies.is_empty(), by_rank > 0);
            if matches!(body, Body::Ranks(_)) {
                by_rank -= 1;
            }
            used += frame(&range) + body.weight();
            replies.push(Reply {
                covers: self.covers(&range),
                range,
                body,
            });
        }
        replies.extend(later.into_iter().map(|range| Reply {
            range,
            body: Body::Later,
            covers: Cover::No,
        }));
        replies
    }

    pub(super) fn answer(&mut self, from: WorkerId, asks: &[Ask<N, I>]) -> Vec<Reply<N, I>> {
        let mut asked = Vec::new();
        let mut later = Vec::new();
        for a in asks.iter().filter(|a| !a.range.is_empty()) {
            if !a.cover || self.covered.covers(&a.range) {
                asked.push((a.range.clone(), Some(&a.claim)));
                continue;
            }
            // What the asker claimed of the whole range says nothing of a
            // part of it, unless it named its items.
            let named = |c: &&Claim<N, I>| !matches!(c, Claim::Digest(_));
            let claim = Some(&a.claim).filter(named);
            let within = self.covered.within(&a.range);
            asked.extend(within.into_iter().map(|r| (r, claim)));
            later.extend(self.covered.missing(&a.range));
        }
        if !later.is_empty() {
            let kept = self.kept.entry(from).or_default();
            for r in &later {
                kept.insert(r.clone());
            }
            if kept.len() > self.limits.kept
                && let Some(span) = kept.span()
            {
                kept.insert(span);
            }
        }
        self.answer_to(from, asked, later)
    }

    /// The answers to `to` about `asked`, by rank no more than its credit
    /// allows, each of which lends it one check.
    pub(super) fn answer_to(
        &mut self,
        to: WorkerId,
        asked: Vec<Asked<'_, N, I>>,
        later: Vec<Range<N>>,
    ) -> Vec<Reply<N, I>> {
        let replies = self.replies(asked, later, self.credit(to));
        let lent = replies
            .iter()
            .filter(|r| matches!(r.body, Body::Ranks(_)))
            .count();
        if lent == 0 {
            self.lent.remove(&to);
        } else {
            self.lent.insert(to, lent);
        }
        replies
    }

    /// Answers the questions it kept, as far as it covers them now.
    pub(super) fn answer_kept(&mut self, out: &mut Vec<Output<N, I>>) {
        for (to, mut kept) in std::mem::take(&mut self.kept) {
            let ready: Vec<_> = kept.iter().flat_map(|r| self.covered.within(r)).collect();
            if !ready.is_empty() {
                for r in &ready {
                    kept.remove(r);
                }
                let asked = ready.into_iter().map(|r| (r, None)).collect();
                // Unclaimed, so none by rank.
                let replies = self.replies(asked, Vec::new(), 0);
                out.push(Output::Send(to, Message::Answer(replies)));
            }
            if !kept.is_empty() {
                self.kept.insert(to, kept);
            }
        }
    }

    /// The weight of `claim` in a question.
    pub(super) fn claim_weight(claim: &Claim<N, I>) -> u64 {
        match claim {
            Claim::Digest(_) => Digest::WEIGHT,
            Claim::Items(items) => weight_of(items),
            Claim::Ranks(ranks) => weight_of_ranks(ranks),
            Claim::Named(named) => weight_of_named(named),
        }
    }
}
