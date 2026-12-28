//! Which members reach which: the links among them, and the paths that
//! hold messages take.
//!
//! The links form a graph over all six members, candidates and voters
//! alike. A hold message goes over a direct link, or through one or two
//! other members, as the runtime's relays carry it (`member_link`, with a
//! hop limit of two relays): every member relays, voters included. A
//! reply goes back the way its request came.
//!
//! The model counts only the paths that the relay order is sure to try:
//! those whose links membership's `via` records list (protocol section
//! 9.8). A path from `s` to `t` takes a direct link; or one relay `m` that
//! `t` lists; or relays `a` then `b`, where `t` lists `b` and one of `a`
//! and `b` lists the other; the first link is always `s`'s own. Each
//! member lists up to [`VIA_COUNT`] members it links to; the runtime
//! picks them by `place`, and the model takes the least ids instead, the
//! same choice wherever a member has no more links than that
//! ([`WaitsModel::via_chooses`]).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use noxerve_placement::WorkerId;

use super::{CANDIDATES, DEAD_VOTERS, VOTERS, WaitsModel};

/// Who reaches whom over a model's links, worked out on first use. It holds
/// the links as the bits of [`WaitsModel::graph`], and a bit for each pair
/// of members. A model whose links change after works it out anew.
#[derive(Clone, Debug, Default)]
pub struct Reach(OnceLock<(u16, u64)>, OnceLock<(usize, usize)>);

/// The most members that one lists in its `via` record.
pub const VIA_COUNT: usize = 3;

/// Every member that sends or relays hold messages.
const MEMBERS: [WorkerId; 6] = [
    CANDIDATES[0],
    CANDIDATES[1],
    CANDIDATES[2],
    VOTERS[0],
    VOTERS[1],
    VOTERS[2],
];

/// The 15 pairs of members, in the order of the bits of
/// [`WaitsModel::graph`].
pub fn pairs() -> Vec<(WorkerId, WorkerId)> {
    (MEMBERS.iter().enumerate())
        .flat_map(|(i, &a)| MEMBERS[i + 1..].iter().map(move |&b| (a, b)))
        .collect()
}

fn pair(a: WorkerId, b: WorkerId) -> (WorkerId, WorkerId) {
    (a.min(b), a.max(b))
}

impl WaitsModel {
    /// A model over the links `links`, each up both ways.
    fn over(links: impl IntoIterator<Item = (WorkerId, WorkerId)>) -> Self {
        Self {
            links: links.into_iter().map(|(a, b)| pair(a, b)).collect(),
            beats: 0,
            reranks: 0,
            misses: 0,
            probes: 0,
            lates: 0,
            reopens: 0,
            delays: 0,
            revives: 0,
            lets_go: 0,
            seen: Default::default(),
            prune: true,
            counts: false,
            reach: Default::default(),
            cut: 0,
            dead_voters: false,
        }
    }

    /// Each candidate linked to the voters it is listed with, and to
    /// nothing else; through relays, it may reach more.
    pub fn new(reach: &[(WorkerId, &[WorkerId])]) -> Self {
        Self::over((reach.iter()).flat_map(|&(c, vs)| vs.iter().map(move |&v| (c, v))))
    }

    /// Reach pattern `bits`, linked as [`new`](Self::new) links: bit
    /// `3c + v` set when candidate `c` links to voter `v`, both counted
    /// from 0.
    pub fn pattern(bits: u16) -> Self {
        Self::over(
            (0..9)
                .filter(|i| bits & (1 << i) != 0)
                .map(|i| (CANDIDATES[i / 3], VOTERS[i % 3])),
        )
    }

    /// The graph `bits` over all members: bit `i` set when the `i`th of
    /// [`pairs`] links.
    pub fn graph(bits: u16) -> Self {
        let pairs = pairs();
        Self::over((0..15).filter(|i| bits & (1 << i) != 0).map(|i| pairs[i]))
    }

    /// Links each candidate to each other one as well.
    pub fn with_candidates_linked(mut self) -> Self {
        for (i, &a) in CANDIDATES.iter().enumerate() {
            for &b in &CANDIDATES[i + 1..] {
                self.links.insert(pair(a, b));
            }
        }
        self
    }

    fn linked(&self, a: WorkerId, b: WorkerId) -> bool {
        self.links.contains(&pair(a, b))
    }

    /// The members that `member` lists in its `via` record: the least of
    /// those it links to, up to [`VIA_COUNT`].
    fn via(&self, member: WorkerId) -> impl Iterator<Item = WorkerId> + '_ {
        let mut linked: Vec<WorkerId> = (MEMBERS.into_iter())
            .filter(|&m| m != member && self.linked(m, member))
            .collect();
        linked.sort_unstable();
        linked.into_iter().take(VIA_COUNT)
    }

    fn lists(&self, member: WorkerId, other: WorkerId) -> bool {
        self.via(member).any(|m| m == other)
    }

    /// Whether some member links to more than [`VIA_COUNT`] others, so
    /// that the model's choice of its `via` record, the least ids, may not
    /// be the runtime's.
    pub fn via_chooses(&self) -> bool {
        MEMBERS.into_iter().any(|m| {
            let links = MEMBERS
                .iter()
                .filter(|&&o| o != m && self.linked(o, m))
                .count();
            links > VIA_COUNT
        })
    }

    /// Whether a hold message from `from` comes to `to`: over a direct
    /// link, or through one or two relays along links that `via` records
    /// list, a path of at most three links (see the module's doc). It is
    /// asked at every step, so the answers for the links of the model are
    /// worked out once, and again for other links only if they change.
    pub fn reaches(&self, from: WorkerId, to: WorkerId) -> bool {
        let at = |m: WorkerId| MEMBERS.iter().position(|&x| x == m);
        let (Some(f), Some(t), Some(key)) = (at(from), at(to), self.graph_bits()) else {
            return self.reaches_by_paths(from, to);
        };
        let table = || -> u64 {
            let mut table = 0;
            for (i, &a) in MEMBERS.iter().enumerate() {
                for (j, &b) in MEMBERS.iter().enumerate() {
                    if self.reaches_by_paths(a, b) {
                        table |= 1 << (i * MEMBERS.len() + j);
                    }
                }
            }
            table
        };
        let &(held, reach) = self.reach.0.get_or_init(|| (key, table()));
        let reach = if held == key { reach } else { table() };
        reach & (1 << (f * MEMBERS.len() + t)) != 0
    }

    /// The links of the model as the bits of [`graph`](Self::graph), if
    /// each is between two of its members.
    fn graph_bits(&self) -> Option<u16> {
        let at = |m: WorkerId| MEMBERS.iter().position(|&x| x == m);
        let mut bits = 0u16;
        for &(a, b) in &self.links {
            let (i, j) = (at(a)?, at(b)?);
            let (i, j) = (i.min(j), i.max(j));
            if i == j {
                return None;
            }
            // The pairs from member i start after those of the members
            // before it: 5 + 4 + ... of them.
            let row: usize = (0..i).map(|k| MEMBERS.len() - 1 - k).sum();
            bits |= 1 << (row + j - i - 1);
        }
        Some(bits)
    }

    fn reaches_by_paths(&self, from: WorkerId, to: WorkerId) -> bool {
        let relays = || MEMBERS.into_iter().filter(move |&m| m != from && m != to);
        self.linked(from, to)
            || relays().any(|b| {
                self.linked(b, to)
                    && self.lists(to, b)
                    && (self.linked(from, b)
                        || relays().any(|a| {
                            a != b
                                && self.linked(from, a)
                                && self.linked(a, b)
                                && (self.lists(a, b) || self.lists(b, a))
                        }))
            })
    }

    /// The voters out of `candidate`'s reach.
    pub(super) fn gone(&self, candidate: WorkerId) -> BTreeSet<WorkerId> {
        let dead = DEAD_VOTERS.into_iter().filter(|_| self.dead_voters);
        (VOTERS.into_iter())
            .filter(|&v| !self.reaches(candidate, v))
            .chain(dead)
            .collect()
    }

    /// The other candidates out of `candidate`'s reach, which membership
    /// has in its view.
    pub(super) fn apart(&self, candidate: WorkerId) -> BTreeSet<WorkerId> {
        (CANDIDATES.into_iter())
            .filter(|&c| c != candidate && !self.reaches(candidate, c))
            .collect()
    }

    /// Whether some candidate reaches a quorum of voters.
    pub fn some_reaches(&self) -> bool {
        CANDIDATES.iter().any(|&c| self.reaches_quorum(c))
    }

    /// Whether `candidate` reaches a quorum of voters.
    pub(super) fn reaches_quorum(&self, candidate: WorkerId) -> bool {
        let voters = self.voter_count();
        let quorum = || self.config().quorum();
        let &(held, quorum) = self.reach.1.get_or_init(|| (voters, quorum()));
        let quorum = if held == voters {
            quorum
        } else {
            self.config().quorum()
        };
        self.gone(candidate).len() <= voters - quorum
    }

    /// Who reaches whom: bit `3c + v` set when candidate `c` reaches voter
    /// `v`, and bits 9 to 14 when 10 reaches 20, 10 reaches 30, 20 reaches
    /// 30, and the other way around, in that order. Two models alike in it
    /// behave alike.
    pub fn reach(&self) -> u16 {
        let voters = (0..9)
            .filter(|i| self.reaches(CANDIDATES[i / 3], VOTERS[i % 3]))
            .map(|i| 1 << i);
        let peers = [(0, 1), (0, 2), (1, 2), (1, 0), (2, 0), (2, 1)]
            .into_iter()
            .enumerate()
            .filter(|&(_, (a, b))| self.reaches(CANDIDATES[a], CANDIDATES[b]))
            .map(|(i, _)| 1 << (9 + i));
        voters.chain(peers).sum()
    }
}
