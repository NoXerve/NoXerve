//! Relays: the order in which a worker tries the members that may pass a
//! stream on to a member it cannot link to ([placement.md, "Relays"]).
//!
//! Each member lists, in its membership metadata (`via`), up to
//! [`VIA_COUNT`] members that hold a direct link to it. A link between two
//! members is **listed** when either end lists the other. A **listed path**
//! from a worker `s` to a member `t` is `s, d, t` or `s, x, d, t` where `s`
//! holds an open direct link to the first relay, `t` lists `d`, and, on
//! the longer path, the link between `x` and `d` is listed.
//!
//! [`order`] ranks the candidates in five classes, each by a rendezvous
//! score keyed by the worker and `t`, so that the workers that need a
//! relay to one member spread over the relays it lists, and no relay of a
//! busy member carries all its relayed streams:
//!
//! 1. the members `t` lists that the worker holds a link to;
//! 2. the members the worker holds a link to that a listed link joins to a
//!    member `t` lists;
//! 3. the other members the worker holds a link to;
//! 4. the other members `t` lists, unless a direct link to them failed
//!    lately (they are **unlinked**);
//! 5. the rest of the view, unless unlinked.
//!
//! Classes 1 to 3 need no dial, and come before every class that does: a
//! dial may take as long as the worker lets it, and a longer path through
//! a link the worker holds costs less than a dial that hangs. Within them
//! the listed paths come first. Classes 2 and 3 need a second relay, and
//! come apart only when the path may still pass through two.
//!
//! The last relay ranks only its own links and the members `t` lists,
//! never the whole view: after class 1, the members it holds a link to
//! that list `t` themselves, then its other links, then class 4. If `t`
//! says that it dialled every link it holds (`via-dialled`: it accepted
//! none, so only members it dialled can reach it), class 4 comes right
//! after the links that list `t` instead, before the other links. What `t` lists is a hint, never a bound: a list
//! is cut at [`VIA_ALONE`] members and may be stale, as may the flag, so
//! no member the relay holds a link to is left out for not being on it.
//!
//! A relay that answered lately that it has no path to
//! `t` is **marked**: it keeps its class, but comes after every member
//! that is not, so a path it loses and regains is still found. The order
//! is a function of the records and of the worker's own links: whom class
//! 3 puts first is fixed by them, and a relay that fails is unlinked or
//! marked, so the next attempt moves on.
//!
//! **What it promises.** With current records, when a listed path exists,
//! the first stream the worker opens goes along one, each relay taking the
//! first of its own order. An attempt opens at most [`RELAY_TRIES`] streams
//! and dials at most [`DIALS`] members. A path made only of links that
//! neither end lists is found only by class 3, 4 or 5, if at all: finding it
//! surely would take asking every member the worker links to.
//!
//! [placement.md, "Relays"]: ../../../docs/placement.md#relays

use std::collections::BTreeSet;

use crate::{GroupSalt, View, WorkerId, place};

/// How many members a member lists in its `via` metadata.
pub const VIA_COUNT: usize = 3;

/// How many members a member lists in its `via` metadata when it accepted
/// none of its direct links, as a member that accepts no links: all of
/// them, up to this many, so that every path to it through a link it holds
/// is listed.
pub const VIA_ALONE: usize = 8;

/// How many of its `links` direct links a member lists: up to
/// [`VIA_ALONE`] if it `accepted` none of them, else up to [`VIA_COUNT`].
/// A member that accepted no link may accept none, and then every path to
/// it runs through a link it holds: listing them all makes each such path
/// a listed one.
pub fn via_count(links: usize, accepted: bool) -> usize {
    let most = if accepted { VIA_COUNT } else { VIA_ALONE };
    links.min(most)
}

/// How many relayed streams one attempt opens at most.
pub const RELAY_TRIES: usize = 3;

/// How many members one attempt dials at most, to use them as relays.
pub const DIALS: usize = VIA_COUNT + RELAY_TRIES;

/// What a worker knows of links when it orders relays.
pub trait Links {
    /// The members that `worker` lists as holding a direct link to it, as
    /// this worker's records have it.
    fn via(&self, worker: WorkerId) -> Vec<WorkerId>;
    /// Whether this worker holds an open direct link to `worker`.
    fn linked(&self, worker: WorkerId) -> bool;
    /// Whether a direct link from this worker to `worker` failed lately.
    fn unlinked(&self, worker: WorkerId) -> bool;
    /// Whether `relay` lately answered this worker that it has no path to
    /// `to`.
    fn no_path(&self, relay: WorkerId, to: WorkerId) -> bool;
    /// The members this worker holds an open direct link to.
    fn held(&self) -> Vec<WorkerId>;
    /// Whether `worker` says that it dialled every direct link it holds
    /// (`via-dialled`): it accepted none, so only the members it dialled,
    /// which it lists as many as fit, can reach it.
    fn dialled(&self, worker: WorkerId) -> bool;
    /// The members that list `worker` as holding a direct link to them.
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId>;
}

/// One relay to try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The member.
    pub worker: WorkerId,
    /// Whether trying it needs a dial: the worker holds no link to it.
    pub dial: bool,
}

/// The relays that worker `me` tries for `to`, best first, leaving out
/// `exclude`. `relays` is how many relays the path may still pass through,
/// the candidate's own place included: with one, only members that may
/// link to `to` directly are candidates. `domain` separates services, as
/// in [`place`].
#[allow(clippy::too_many_arguments)]
pub fn order(
    salt: &GroupSalt,
    domain: &[u8],
    view: &View,
    me: WorkerId,
    to: WorkerId,
    exclude: &[WorkerId],
    relays: u8,
    links: &impl Links,
) -> Vec<Candidate> {
    let left_out = |w: WorkerId| w == me || w == to || exclude.contains(&w) || !view.contains(w);
    let listed: BTreeSet<WorkerId> = links
        .via(to)
        .into_iter()
        .filter(|&w| !left_out(w))
        .collect();
    // Keyed by the caller too: the classes, and with them the dials, are
    // the same for every caller, and each draws its own order within them.
    let key = [me.to_be_bytes(), to.to_be_bytes()].concat();
    let rank = |ids: Vec<WorkerId>| {
        let n = ids.len();
        place(salt, &View::new(0, ids), domain, &key, n)
    };
    let linked = |w: &WorkerId| links.linked(*w);
    let unlinked = |w: &WorkerId| links.unlinked(*w);
    let ranked = |classes: Vec<Vec<WorkerId>>| {
        let ranked: Vec<WorkerId> = classes.into_iter().flat_map(rank).collect();
        // A mark demotes: the marked come last, in the same order.
        let (fresh, marked): (Vec<_>, Vec<_>) =
            ranked.into_iter().partition(|&w| !links.no_path(w, to));
        (fresh.into_iter().chain(marked))
            .map(|worker| Candidate {
                worker,
                dial: !links.linked(worker),
            })
            .collect::<Vec<_>>()
    };

    let to_dial: Vec<WorkerId> = (listed.iter().copied())
        .filter(|w| !linked(w) && !unlinked(w))
        .collect();
    let mut classes: Vec<Vec<WorkerId>> = vec![listed.iter().copied().filter(linked).collect()];
    if relays < 2 {
        // The last relay: only its own links and the members `to` lists
        // are ranked, never the whole view. Of its links, those to members
        // that list `to` come first: they hold a link to it.
        let listing: BTreeSet<WorkerId> = links.listing(to).into_iter().collect();
        let (lists, rest): (Vec<WorkerId>, Vec<WorkerId>) = (links.held().into_iter())
            .filter(|&w| !left_out(w) && !listed.contains(&w))
            .partition(|w| listing.contains(w));
        if links.dialled(to) {
            // `to` says it dialled every link it holds: the members it
            // lists come first, and the links that say they lead to it
            // before any dial; its other links after them.
            classes.extend([lists, to_dial, rest]);
        } else {
            classes.extend([lists, rest, to_dial]);
        }
        return ranked(classes);
    }
    let others: Vec<WorkerId> = (view.members().iter().copied())
        .filter(|&w| !left_out(w) && !listed.contains(&w))
        .collect();
    let held: Vec<WorkerId> = others.iter().copied().filter(linked).collect();
    // Members that list a member `to` lists, or that one lists.
    let near: BTreeSet<WorkerId> = listed.iter().flat_map(|&d| links.via(d)).collect();
    let joined =
        |x: &WorkerId| near.contains(x) || links.via(*x).iter().any(|d| listed.contains(d));
    let (two, three) = held.into_iter().partition(joined);
    classes.extend([two, three, to_dial]);
    classes.push(
        others
            .into_iter()
            .filter(|w| !linked(w) && !unlinked(w))
            .collect(),
    );

    ranked(classes)
}

#[cfg(test)]
mod tests;
