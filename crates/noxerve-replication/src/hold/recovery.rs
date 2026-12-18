//! A voter that lost its state recovers from the other voters of its set
//! before it votes again.
//!
//! # Why reading is not enough
//!
//! Before it lost its state, the voter may have voted in a round that has
//! not ended: a candidate holds its vote, and counts it. From nothing, it
//! could vote again in that epoch for another candidate, and two quorums
//! would grant one epoch. So it reads the other voters of its set, enough
//! that every quorum holds one of them besides itself, and each voter it
//! reads **records** the recovery, the worker and the incarnation it
//! recovers in, before it answers. Every reply of a voter names the
//! recoveries it recorded, and its own incarnation, and a candidate or a
//! mover drops a reply from an incarnation older than a recovery it learns
//! of ([`Fencing`]). Take a quorum `Q` that counts the voter's vote from
//! before the loss: every other voter of `Q` voted either before it
//! answered the recovery, and the recovering voter read that vote, or
//! after, and its reply names the recovery, which drops the older vote.
//!
//! # What the voter recovers
//!
//! The newest epoch it read, which it takes as released: it votes only for
//! newer epochs from then on, never again for one it may have voted for in
//! a round it no longer knows. The newest state version; the largest
//! ballot promised and the move sealed under the largest ballot, as a round
//! of Paxos recovers an acceptor; the longest chain of moves; and every
//! recovery the voters it read recorded, which it names in its replies
//! from then on, so that a recovery stays known to candidates however
//! many voters lose their state one after another. A voter
//! whose answer names moves from the set being read to a later one is
//! followed: the recovery starts again on the set the moves end at.
//!
//! Only an install moves a voter to another set, and it clears everything
//! that belongs to the old one. So a voter read that still belongs to
//! another set says nothing of this one: of what it keeps of moves, its
//! promise, its seal and the chain, nothing is taken. Its answer counts,
//! since it recorded the recovery. But a set that a move made, of which no
//! voter read was installed, has no floor yet that this voter could take:
//! the recovery waits until one that was installed answers, or the move's
//! install reaches one. A voter outside its set, which a move may have made
//! one of the new set's before it lost its state, recovers in the same way:
//! it answers no install, and starts on the new set once a voter of the old
//! one names the move to it.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Faults, Instance, MoveCertificate, MoveDurable, Scheme, VoterDurable, follow};
use crate::Incarnation;

/// What a voter answers to a recovery read: its state, the moves it keeps,
/// and the set it is pinned to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryAnswer {
    /// Its durable state.
    pub durable: VoterDurable,
    /// What it keeps of moves.
    pub moving: MoveDurable,
    /// The set it is pinned to.
    pub set: Vec<WorkerId>,
    /// The recoveries it recorded.
    pub recorded: Vec<(WorkerId, Incarnation)>,
}

/// The state a voter takes once it has recovered.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recovered {
    /// Its durable state: the newest epoch read, released.
    pub durable: VoterDurable,
    /// What it keeps of moves.
    pub moving: MoveDurable,
    /// The set it is pinned to.
    pub set: Vec<WorkerId>,
    /// The recoveries the voters it read recorded: it records them too.
    pub recorded: Vec<(WorkerId, Incarnation)>,
}

/// How many others of `set` a recovering `me` must read so that every
/// quorum of `set` holds one of them besides `me`; `None` if `set` does not
/// hold `me`, or has too few others for that, as a set of one.
pub fn recovery_reads(set: &[WorkerId], me: WorkerId, faults: Faults) -> Option<usize> {
    let n = set.len();
    let q = faults.quorum(n);
    let others = set.iter().filter(|&&w| w != me).count();
    let needed = n - q + 1;
    (set.contains(&me) && needed <= others).then_some(needed)
}

/// The recovery of one voter, as a state machine: it asks the others of
/// its set, takes their answers, and says when it has read enough. Its only
/// notion of time is its own rounds ([`VoterRecovery::tick`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VoterRecovery {
    me: WorkerId,
    faults: Faults,
    set: Vec<WorkerId>,
    /// The moves that brought the hold to `set`, as far as known.
    chain: Vec<MoveCertificate>,
    answers: BTreeMap<WorkerId, RecoveryAnswer>,
    resend: u64,
    quiet: u64,
}

impl VoterRecovery {
    /// Starts the recovery of `me` on `set`, asking again every `resend`
    /// rounds. Returns the voters to ask.
    pub fn start(
        me: WorkerId,
        set: Vec<WorkerId>,
        faults: Faults,
        resend: u64,
    ) -> (Self, Vec<WorkerId>) {
        let r = Self {
            me,
            faults,
            set,
            chain: Vec::new(),
            answers: BTreeMap::new(),
            resend: resend.max(1),
            quiet: 0,
        };
        let ask = r.unanswered();
        (r, ask)
    }

    /// The set being read.
    pub fn set(&self) -> &[WorkerId] {
        &self.set
    }

    fn unanswered(&self) -> Vec<WorkerId> {
        self.set
            .iter()
            .copied()
            .filter(|&w| w != self.me && !self.answers.contains_key(&w))
            .collect()
    }

    /// Takes `from`'s answer. If it names moves from the set being read to
    /// a later set that holds this voter, each signed by a quorum of the
    /// set before it, the recovery starts again there: returns the voters
    /// to ask.
    pub fn handle(
        &mut self,
        from: WorkerId,
        answer: RecoveryAnswer,
        instance: &Instance,
        scheme: Scheme,
    ) -> Vec<WorkerId> {
        if from == self.me || !self.set.contains(&from) {
            return Vec::new();
        }
        let moves = &answer.moving.moves;
        if let Some(i) = moves.iter().position(|m| m.from == self.set)
            && let Ok(end) = follow(&moves[i..], &self.set, instance, self.faults, scheme)
            && end.contains(&self.me)
        {
            self.set = end;
            self.chain.clone_from(moves);
            self.answers.clear();
            self.quiet = 0;
            return self.unanswered();
        }
        self.answers.insert(from, answer);
        Vec::new()
    }

    /// One round: the voters to ask again, every `resend` rounds.
    pub fn tick(&mut self) -> Vec<WorkerId> {
        if self.done().is_some() {
            return Vec::new();
        }
        self.quiet += 1;
        if self.quiet < self.resend {
            return Vec::new();
        }
        self.quiet = 0;
        self.unanswered()
    }

    /// The state to take, once enough voters answered, one of them a voter
    /// of the set, if any is pinned at all.
    pub fn done(&self) -> Option<Recovered> {
        let needed = recovery_reads(&self.set, self.me, self.faults)?;
        let mut sets = self.answers.values().map(|a| &a.set);
        let installed = sets.clone().any(|set| *set == self.set) || sets.all(|set| set.is_empty());
        if self.answers.len() < needed || !installed {
            return None;
        }
        let mut durable = VoterDurable::default();
        let mut moving = MoveDurable {
            moves: self.chain.clone(),
            ..MoveDurable::default()
        };
        let mut recorded: BTreeMap<WorkerId, Incarnation> = BTreeMap::new();
        for a in self.answers.values() {
            for &(w, inc) in &a.recorded {
                let known = recorded.entry(w).or_default();
                *known = (*known).max(inc);
            }
            if a.durable.highest > durable.highest {
                durable.highest = a.durable.highest;
                durable.holder = a.durable.holder;
            }
            durable.version = durable.version.max(a.durable.version);
            if a.set != self.set {
                continue;
            }
            moving.promised = moving.promised.max(a.moving.promised);
            if a.moving.sealed.as_ref().map(|s| s.0) > moving.sealed.as_ref().map(|s| s.0) {
                moving.sealed.clone_from(&a.moving.sealed);
            }
            if a.moving.moves.len() > moving.moves.len() {
                moving.moves.clone_from(&a.moving.moves);
            }
        }
        // It votes only above every epoch it read: one it may have voted
        // for before the loss is never voted for again.
        durable.released = true;
        Some(Recovered {
            durable,
            moving,
            set: self.set.clone(),
            recorded: recorded.into_iter().collect(),
        })
    }
}

/// What a candidate or a mover knows of voters' lifetimes, to drop replies
/// from a lifetime that a recovery has since ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Fencing {
    /// The incarnation of the reply being taken, by voter.
    current: BTreeMap<WorkerId, Incarnation>,
    /// The newest recovery known, by voter: replies from older
    /// incarnations count for nothing.
    recovered: BTreeMap<WorkerId, Incarnation>,
}

impl Fencing {
    /// Takes in that the next reply from `from` comes from its incarnation
    /// `incarnation`, and names the recoveries `recovered`. Returns the
    /// recoveries it did not know of.
    pub fn learn(
        &mut self,
        from: WorkerId,
        incarnation: Incarnation,
        recovered: &[(WorkerId, Incarnation)],
    ) -> Vec<(WorkerId, Incarnation)> {
        self.current.insert(from, incarnation);
        let mut new = Vec::new();
        for &(w, inc) in recovered {
            let known = self.recovered.entry(w).or_default();
            if inc > *known {
                *known = inc;
                new.push((w, inc));
            }
        }
        new
    }

    /// The incarnation the next reply from `from` comes from.
    pub fn current(&self, from: WorkerId) -> Incarnation {
        self.current.get(&from).copied().unwrap_or_default()
    }

    /// Whether a reply from `from`'s incarnation `incarnation` counts: no
    /// recovery of a later incarnation is known.
    pub fn counts(&self, from: WorkerId, incarnation: Incarnation) -> bool {
        self.recovered
            .get(&from)
            .is_none_or(|&recovered| incarnation >= recovered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voter_reads_enough_others_that_every_quorum_holds_one() {
        let c = Faults::Crash;
        assert_eq!(recovery_reads(&[1], 1, c), None);
        assert_eq!(recovery_reads(&[1, 2], 1, c), Some(1));
        assert_eq!(recovery_reads(&[1, 2, 3], 1, c), Some(2));
        assert_eq!(recovery_reads(&[1, 2, 3, 4, 5], 1, c), Some(3));
        assert_eq!(recovery_reads(&[2, 3, 4], 1, c), None);
    }

    /// A voter that missed a move's install still belongs to the old set:
    /// what it promised and sealed there is nothing to the new set, whose
    /// recovering voter would refuse every grant for it.
    #[test]
    fn a_recovery_takes_no_freeze_of_another_set() {
        let (two, three) = (vec![1, 2], vec![1, 2, 3]);
        let ballot = super::super::Ballot { round: 4, mover: 1 };
        let answer = |set: &Vec<WorkerId>, moving| RecoveryAnswer {
            durable: VoterDurable::default(),
            moving,
            set: set.clone(),
            recorded: Vec::new(),
        };
        let behind = MoveDurable {
            promised: ballot,
            sealed: Some((ballot, three.clone())),
            moves: Vec::new(),
        };
        let instance = Instance::default();
        for (set, taken) in [(&two, false), (&three, true)] {
            let (mut r, _) = VoterRecovery::start(3, three.clone(), Faults::Crash, 1);
            r.handle(1, answer(set, behind.clone()), &instance, Scheme::ED25519);
            let other = answer(&three, MoveDurable::default());
            r.handle(2, other, &instance, Scheme::ED25519);
            let moving = r.done().expect("recovered").moving;
            assert_eq!(moving.frozen(), taken, "{set:?}");
            assert_eq!(moving.sealed.is_some(), taken, "{set:?}");
        }
    }

    /// Voters that missed the install know no floor of the new set: one that
    /// recovers from them alone would grant epochs that the old set did. It
    /// waits for one that was installed. Voters pinned to nothing say that
    /// no move made the set.
    #[test]
    fn a_recovery_waits_for_a_voter_of_the_set() {
        let (two, three) = (vec![1, 2], vec![1, 2, 3]);
        let answer = |set: &[WorkerId]| RecoveryAnswer {
            durable: VoterDurable::default(),
            moving: MoveDurable::default(),
            set: set.to_vec(),
            recorded: Vec::new(),
        };
        let instance = Instance::default();
        let start = || VoterRecovery::start(3, three.clone(), Faults::Crash, 1).0;
        let mut r = start();
        for voter in [1, 2] {
            r.handle(voter, answer(&two), &instance, Scheme::ED25519);
        }
        assert_eq!(r.done(), None);
        r.handle(2, answer(&three), &instance, Scheme::ED25519);
        assert_eq!(r.done().expect("recovered").set, three);
        let mut r = start();
        for voter in [1, 2] {
            r.handle(voter, answer(&[]), &instance, Scheme::ED25519);
        }
        assert_eq!(r.done().expect("recovered").set, three);
    }

    #[test]
    fn a_reply_from_before_a_recovery_counts_for_nothing() {
        let mut f = Fencing::default();
        assert!(f.counts(1, 1));
        assert_eq!(f.learn(2, 1, &[(1, 2)]), [(1, 2)]);
        assert!(!f.counts(1, 1));
        assert!(f.counts(1, 2));
        assert_eq!(f.learn(3, 1, &[(1, 2)]), []);
    }
}
