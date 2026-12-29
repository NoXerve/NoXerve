//! The mover: one move of a hold's voter set, as the module that moves a
//! hold describes it: the look at the new set, the freeze and seal on the
//! old set, then the install on the new one.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::{
    Ballot, Faults, Fencing, Instance, MoveCertificate, MoveOf, MoveReply, MoveRequest, MoveSeal,
    Scheme, Sealed, follow,
};
use crate::Incarnation;

/// A move's stage, for a [`Mover`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Stage {
    Look,
    Freeze,
    Seal,
    Install,
    Done,
    Refused(Ballot),
    GaveUp,
}

/// How a move ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MoveOutcome {
    /// A quorum of the new set installed the moves; the last ends at it.
    Moved {
        /// The moves, oldest first.
        chain: Vec<MoveCertificate>,
    },
    /// A voter promised a larger ballot: move again above it.
    Refused {
        /// That ballot.
        promised: Ballot,
    },
    /// It cannot end otherwise. A voter of either set may answer no more,
    /// as a link to it closed or membership took it for dead or gone
    /// ([`Mover::lost`]), or no voter sealed a move and there is no other
    /// set to move to.
    GaveUp,
}

/// One move of a hold's voter set, as its mover runs it: the look at the
/// new set, the freeze and seal on the old set, then the install on the new
/// one. It resends what is unanswered on its own rounds ([`Mover::tick`]),
/// and ends on answers and on the loss of a voter, never by its age.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Mover {
    instance: Instance,
    faults: Faults,
    scheme: Scheme,
    ballot: Ballot,
    from: Vec<WorkerId>,
    /// The new set: the mover's own until a promise names a sealed one.
    to: Vec<WorkerId>,
    stage: Stage,
    /// The voters of the new set that can vote.
    ready: BTreeSet<WorkerId>,
    promised: BTreeMap<WorkerId, (Option<Sealed>, Vec<MoveCertificate>)>,
    seals: BTreeMap<WorkerId, MoveSeal>,
    installed: BTreeSet<WorkerId>,
    /// The voters' lifetimes, and the recoveries that ended some.
    fencing: Fencing,
    /// The incarnation of each voter whose answer counts.
    lives: BTreeMap<WorkerId, Incarnation>,
    /// The moves into `from`, then the new one once sealed.
    chain: Vec<MoveCertificate>,
    quiet: u64,
    resend: u64,
}

impl Mover {
    /// Starts a move of `from` to `to` under `ballot`, after the moves
    /// `chain` that brought the hold to `from`. Unanswered requests go out
    /// again every `resend` rounds.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        instance: Instance,
        faults: Faults,
        scheme: Scheme,
        ballot: Ballot,
        from: Vec<WorkerId>,
        to: Vec<WorkerId>,
        chain: Vec<MoveCertificate>,
        resend: u64,
    ) -> (Self, Vec<(WorkerId, MoveRequest)>) {
        let mut m = Self {
            instance,
            faults,
            scheme,
            ballot,
            from,
            to,
            stage: Stage::Look,
            ready: BTreeSet::new(),
            promised: BTreeMap::new(),
            seals: BTreeMap::new(),
            installed: BTreeSet::new(),
            fencing: Fencing::default(),
            lives: BTreeMap::new(),
            chain,
            quiet: 0,
            resend: resend.max(1),
        };
        let out = m.send();
        (m, out)
    }

    /// The ballot.
    pub fn ballot(&self) -> Ballot {
        self.ballot
    }

    /// The set that moves.
    pub fn from(&self) -> &[WorkerId] {
        &self.from
    }

    /// The set it moves to, as far as the mover knows yet.
    pub fn to(&self) -> &[WorkerId] {
        &self.to
    }

    /// How the move ended, once it did.
    pub fn outcome(&self) -> Option<MoveOutcome> {
        match &self.stage {
            Stage::Done => Some(MoveOutcome::Moved {
                chain: self.chain.clone(),
            }),
            Stage::Refused(promised) => Some(MoveOutcome::Refused {
                promised: *promised,
            }),
            Stage::GaveUp => Some(MoveOutcome::GaveUp),
            _ => None,
        }
    }

    /// The requests of the current stage, to every voter that has not
    /// answered it.
    fn send(&mut self) -> Vec<(WorkerId, MoveRequest)> {
        self.quiet = 0;
        match self.stage {
            Stage::Look => {
                let asked = self.to.iter().filter(|w| !self.ready.contains(w));
                let from = || self.from.clone();
                asked
                    .map(|&w| (w, MoveRequest::Look { from: from() }))
                    .collect()
            }
            Stage::Freeze => self
                .from
                .iter()
                .filter(|w| !self.promised.contains_key(w))
                .map(|&w| {
                    (
                        w,
                        MoveRequest::Freeze {
                            ballot: self.ballot,
                            from: self.from.clone(),
                        },
                    )
                })
                .collect(),
            Stage::Seal => self
                .from
                .iter()
                .filter(|w| !self.seals.contains_key(w))
                .map(|&w| {
                    (
                        w,
                        MoveRequest::Seal {
                            ballot: self.ballot,
                            from: self.from.clone(),
                            to: self.to.clone(),
                        },
                    )
                })
                .collect(),
            Stage::Install => {
                let all: BTreeSet<WorkerId> = self.from.iter().chain(&self.to).copied().collect();
                all.into_iter()
                    .filter(|w| !self.installed.contains(w))
                    .map(|w| {
                        (
                            w,
                            MoveRequest::Install {
                                chain: self.chain.clone(),
                            },
                        )
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Takes in that the next answer from voter `from` comes from its
    /// incarnation `incarnation`, and names the recoveries `recovered`, as
    /// [`super::HoldCandidate::lifetime_of`] does: a promise, seal or install of a
    /// voter's lifetime that a recovery ended counts for nothing, and is
    /// asked for again.
    pub fn lifetime_of(
        &mut self,
        from: WorkerId,
        incarnation: Incarnation,
        recovered: &[(WorkerId, Incarnation)],
    ) {
        for (voter, inc) in self.fencing.learn(from, incarnation, recovered) {
            if self.lives.get(&voter).is_some_and(|&l| l < inc) {
                self.lives.remove(&voter);
                self.ready.remove(&voter);
                self.promised.remove(&voter);
                self.seals.remove(&voter);
                self.installed.remove(&voter);
            }
        }
    }

    /// Takes the answer of voter `from` and gives the requests that follow.
    pub fn handle(&mut self, from: WorkerId, reply: MoveReply) -> Vec<(WorkerId, MoveRequest)> {
        let life = self.fencing.current(from);
        if !self.fencing.counts(from, life) {
            return Vec::new();
        }
        self.lives.insert(from, life);
        match (self.stage.clone(), reply) {
            (Stage::Look, MoveReply::Ready) if self.to.contains(&from) => {
                self.ready.insert(from);
                if self.ready.len() < self.faults.quorum(self.to.len()) {
                    return Vec::new();
                }
                self.stage = Stage::Freeze;
                self.send()
            }
            (Stage::Freeze | Stage::Seal, MoveReply::Refused { promised })
                if promised > self.ballot =>
            {
                self.stage = Stage::Refused(promised);
                Vec::new()
            }
            (Stage::Freeze | Stage::Seal | Stage::Install, MoveReply::Moved { chain }) => {
                self.moved(chain)
            }
            (
                Stage::Freeze,
                MoveReply::Promised {
                    ballot,
                    sealed,
                    moves,
                    ..
                },
            ) if ballot == self.ballot && self.from.contains(&from) => {
                self.promised.insert(from, (sealed, moves));
                if self.promised.len() < self.faults.quorum(self.from.len()) {
                    return Vec::new();
                }
                // The sealed move with the largest ballot, as Paxos adopts
                // the value accepted under the largest ballot.
                if let Some((_, to)) = self
                    .promised
                    .values()
                    .filter_map(|(s, _)| s.clone())
                    .max_by_key(|(b, _)| *b)
                {
                    self.to = to;
                }
                if let Some(moves) = self
                    .promised
                    .values()
                    .map(|(_, m)| m)
                    .max_by_key(|m| m.len())
                    && moves.len() > self.chain.len()
                {
                    self.chain.clone_from(moves);
                }
                // No voter sealed a move, and the mover has no other set
                // to move to: a set never moves to itself, which would
                // let it move twice.
                if self.to == self.from {
                    self.stage = Stage::GaveUp;
                    return Vec::new();
                }
                self.stage = Stage::Seal;
                self.send()
            }
            (Stage::Seal, MoveReply::Sealed { ballot, seal })
                if ballot == self.ballot
                    && self.from.contains(&from)
                    && self.scheme.owner(&seal.key) == from
                    && seal.verify(
                        MoveOf {
                            instance: &self.instance,
                            ballot,
                            from: &self.from,
                            to: &self.to,
                        },
                        self.scheme,
                    ) =>
            {
                self.seals.insert(from, seal);
                if self.seals.len() < self.faults.quorum(self.from.len()) {
                    return Vec::new();
                }
                self.chain.push(MoveCertificate {
                    ballot: self.ballot,
                    from: self.from.clone(),
                    to: self.to.clone(),
                    seals: self.seals.values().cloned().collect(),
                });
                self.stage = Stage::Install;
                self.send()
            }
            (Stage::Install, MoveReply::Installed) => {
                self.installed.insert(from);
                let in_to = self.to.iter().filter(|w| self.installed.contains(w));
                if in_to.count() >= self.faults.quorum(self.to.len()) {
                    self.stage = Stage::Done;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A voter's set moved already, by `chain`: install it, if it moves
    /// this mover's set.
    fn moved(&mut self, chain: Vec<MoveCertificate>) -> Vec<(WorkerId, MoveRequest)> {
        let Some(i) = chain.iter().position(|c| c.from == self.from) else {
            return Vec::new();
        };
        if follow(
            &chain[i..],
            &self.from,
            &self.instance,
            self.faults,
            self.scheme,
        )
        .is_err()
        {
            return Vec::new();
        }
        if self.stage == Stage::Install && self.chain.len() >= chain.len() {
            return Vec::new();
        }
        // Moves of one hold form one chain: the moves into this mover's
        // set are the mover's own, or the voter's if the mover knew fewer.
        let mut full = if self.chain.len() >= i {
            self.chain[..i].to_vec()
        } else {
            chain[..i].to_vec()
        };
        full.extend_from_slice(&chain[i..]);
        self.to = chain[i].to.clone();
        self.chain = full;
        self.installed.clear();
        self.stage = Stage::Install;
        // A later move of the new set may have moved it on: install up to
        // its end, and count the end set's quorum.
        if let Some(last) = self.chain.last() {
            self.to = last.to.clone();
        }
        self.send()
    }

    /// Voter `voter` may answer this move no more, as a link to it closed
    /// or membership took it for dead or gone. A move that has not ended and
    /// that `voter` is a voter of, in either set, is given up, as what it
    /// sent or answered may be lost with the link.
    pub fn lost(&mut self, voter: WorkerId) {
        let of = self.from.contains(&voter) || self.to.contains(&voter);
        if of && self.outcome().is_none() {
            self.stage = Stage::GaveUp;
        }
    }

    /// One round of the mover's own: resends what is unanswered.
    pub fn tick(&mut self) -> Vec<(WorkerId, MoveRequest)> {
        if self.outcome().is_some() {
            return Vec::new();
        }
        self.quiet += 1;
        if self.quiet >= self.resend {
            return self.send();
        }
        Vec::new()
    }
}
