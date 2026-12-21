//! Which members reach which: the links among them, and the paths that
//! hold messages take.
//!
//! The links form a graph over all six members, candidates and voters
//! alike. A hold message goes over a direct link, or through one or two
//! other members, as the runtime's relays carry it (`member_link`, with a
//! hop limit of two relays): every member relays, voters included. A
//! reply goes back the way its request came.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{BOUND, CANDIDATES, VOTERS, WaitsModel};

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
            seen: Default::default(),
            prune: true,
            counts: true,
            cut: BOUND,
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

    /// Whether a hold message from `from` comes to `to`: over a direct
    /// link, or through one or two relays, a path of at most three links.
    pub fn reaches(&self, from: WorkerId, to: WorkerId) -> bool {
        let relays = || MEMBERS.into_iter().filter(move |&m| m != from && m != to);
        self.linked(from, to)
            || relays().any(|m| {
                self.linked(from, m)
                    && (self.linked(m, to)
                        || relays().any(|n| n != m && self.linked(m, n) && self.linked(n, to)))
            })
    }

    /// The voters out of `candidate`'s reach.
    pub(super) fn gone(&self, candidate: WorkerId) -> BTreeSet<WorkerId> {
        VOTERS
            .into_iter()
            .filter(|&v| !self.reaches(candidate, v))
            .collect()
    }

    /// Whether some candidate reaches a quorum of voters.
    pub fn some_reaches(&self) -> bool {
        CANDIDATES.iter().any(|&c| self.gone(c).len() <= 1)
    }

    /// Who reaches whom: bit `3c + v` set when candidate `c` reaches voter
    /// `v`, and bits 9 to 11 when 10 and 20, 10 and 30, and 20 and 30
    /// reach each other. Two models alike in it behave alike.
    pub fn reach(&self) -> u16 {
        let voters = (0..9)
            .filter(|i| self.reaches(CANDIDATES[i / 3], VOTERS[i % 3]))
            .map(|i| 1 << i);
        let peers = [(0, 1), (0, 2), (1, 2)]
            .into_iter()
            .enumerate()
            .filter(|&(_, (a, b))| self.reaches(CANDIDATES[a], CANDIDATES[b]))
            .map(|(i, _)| 1 << (9 + i));
        voters.chain(peers).sum()
    }
}
