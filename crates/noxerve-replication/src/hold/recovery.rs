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
//! # Which set it belongs to
//!
//! Only an install moves a voter to another set, and it clears everything
//! that belongs to the old one. The voter does not know whether one reached
//! it before the loss, so it searches, as a register's replica does
//! ([`Search`]): it starts at the set it was told of, follows the moves
//! that the voters it reads name to the newest set, and reads a wider set
//! too if one of them sealed a move to it. It belongs to the newest set in
//! which a voter it read was installed. Of one that nobody read was
//! installed in, it answered for nothing: no quorum of that set counts a
//! vote of its own.
//!
//! A voter that the set does not hold recovers in the same way, from the
//! set's voters: it then knows that it answered for nothing on a set it
//! does not know, so a move may take it in. One that must have belonged to
//! a set made by a move, since a voter was installed there, waits for a
//! voter that was: only such a one knows the floor of the set.
//!
//! # What the voter recovers
//!
//! The newest epoch it read: it votes only for newer ones from then on,
//! never again for one it may have voted for in a round it no longer knows.
//! Some lifetime may hold that epoch or an older one by its votes, so it
//! keeps every tenure that may be held, by what the voters of its set say
//! while the others, itself among them, say nothing, as an
//! [open tenure](super::OpenTenure) it cannot sign: it grants nothing while
//! that lifetime is there and has not released it. The newest state
//! version; of the voters of its set, the largest ballot promised and the move sealed under the
//! largest ballot, as a round of Paxos recovers an acceptor; the longest
//! chain of moves; and every recovery the voters it read recorded, which it
//! names in its replies from then on, so that a recovery stays known to
//! candidates however many voters lose their state one after another. A
//! voter read that still belongs to another set says nothing of this one:
//! of what it keeps of moves, its promise, its seal and the chain, nothing
//! is taken. Its answer counts, since it recorded the recovery.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::tenures::{Word, may_be_held};
use super::{Ballot, Faults, Instance, MoveDurable, Scheme, Tenure, VoterDurable, follow};
use crate::sets::{Answer, Basis, Next, Placed, Search, precedes};
use crate::{Incarnation, Stamp};

/// What a voter answers to a recovery read: its state, the moves it keeps,
/// and the set it is pinned to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryAnswer {
    /// Whether the voter knows what it answered before: false if it lost
    /// its state and recovers itself. It then says nothing else.
    pub resolved: bool,
    /// Its durable state.
    pub durable: VoterDurable,
    /// What it keeps of moves.
    pub moving: MoveDurable,
    /// The set it is pinned to, or awaits the moves to.
    pub set: Vec<WorkerId>,
    /// If it awaits the moves to `set`, which it knows by name alone: the
    /// set that one grew from. Empty otherwise.
    pub awaits: Vec<WorkerId>,
    /// The recoveries it recorded.
    pub recorded: Vec<(WorkerId, Incarnation)>,
}

impl Placed for RecoveryAnswer {
    type Ballot = Ballot;

    fn set(&self) -> &[WorkerId] {
        &self.set
    }

    fn from(&self) -> &[WorkerId] {
        let last = self.moving.moves.last().filter(|m| m.to == self.set);
        last.map_or(&self.awaits, |m| &m.from)
    }

    fn is_awaiting(&self) -> bool {
        !self.awaits.is_empty()
    }

    fn sealed(&self) -> Option<(Ballot, &[WorkerId])> {
        let (ballot, to) = self.moving.sealed.as_ref()?;
        Some((*ballot, to))
    }

    fn proves_quorum(&self) -> bool {
        // A voter is pinned by its first vote, which any candidate may ask
        // for; a move seals once a quorum promised.
        self.moving.sealed.is_some()
    }
}

/// The state a voter takes once it has recovered.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recovered {
    /// Its durable state: the newest epoch read, which it granted to
    /// nobody, and the tenures that may be held.
    pub durable: VoterDurable,
    /// What it keeps of moves.
    pub moving: MoveDurable,
    /// The set it is pinned to; empty if the hold has none that the voter
    /// belonged to.
    pub set: Vec<WorkerId>,
    /// The recoveries the voters it read recorded: it records them too.
    pub recorded: Vec<(WorkerId, Incarnation)>,
}

/// The recovery of one voter, as a state machine: it asks the voters of the
/// set it reads, takes their answers, and says when it has read enough. Its
/// only notion of time is its own rounds ([`VoterRecovery::tick`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VoterRecovery {
    me: WorkerId,
    faults: Faults,
    search: Search<RecoveryAnswer>,
    /// The set being read.
    reads: Vec<WorkerId>,
    resend: u64,
    quiet: u64,
}

impl VoterRecovery {
    /// Starts the recovery of `me`, told that the hold is on `set`, where
    /// placement over everyone it knows gives `placed`
    /// ([`Search::places`]), asking again every `resend` rounds. Returns the
    /// voters to ask.
    pub fn start(
        me: WorkerId,
        set: Vec<WorkerId>,
        placed: &[WorkerId],
        faults: Faults,
        resend: u64,
    ) -> (Self, Vec<WorkerId>) {
        let mut search = Search::new(me, set, Vec::new());
        search.places(placed);
        let mut r = Self {
            me,
            faults,
            search,
            reads: Vec::new(),
            resend: resend.max(1),
            quiet: 0,
        };
        let ask = r.next();
        (r, ask)
    }

    /// Takes in that others said the hold is on `set`, which grew from
    /// `from` (empty for a first set). Returns the voters to ask, if it goes
    /// on to read another set.
    pub fn name(&mut self, set: &[WorkerId], from: &[WorkerId]) -> Vec<WorkerId> {
        self.search.name(set, from);
        self.next()
    }

    /// Takes in that placement gives `set` now. Returns the voters to ask,
    /// if it goes on to read another set.
    pub fn places(&mut self, set: &[WorkerId]) -> Vec<WorkerId> {
        self.search.places(set);
        self.next()
    }

    /// The sets the hold may be on, as far as is known.
    pub fn sets(&self) -> Vec<&[WorkerId]> {
        self.search.sets()
    }

    /// Whether everyone it asks has answered, and it still cannot tell which
    /// set the voter belongs to: only a new recovery, after one of them has
    /// taken a set, can.
    pub fn is_stuck(&self) -> bool {
        self.done().is_none() && self.unanswered().is_empty()
    }

    /// The voters of the set being read that have not answered.
    pub fn unanswered(&self) -> Vec<WorkerId> {
        self.left().1
    }

    /// Whether the recovery may still end on answers of the workers that
    /// `reaches` says can answer now: it has ended, or one of the voters it
    /// waits for is in reach. One that waits only for voters out of reach
    /// cannot end until one of them is back, and its voter says so to a
    /// request, where one that may end says nothing yet (docs/protocol.md,
    /// section 7.5). An answer narrows whom it waits for, so a recovery
    /// that waits for some in reach and needs others out of reach is told
    /// apart once those in reach have answered.
    pub fn may_end(&self, reaches: impl Fn(WorkerId) -> bool) -> bool {
        self.done().is_some() || self.unanswered().into_iter().any(reaches)
    }

    /// The set being read: what a request names, and its answer repeats.
    pub fn set(&self) -> &[WorkerId] {
        &self.reads
    }

    /// The set to read, and its voters that have not answered.
    fn left(&self) -> (Vec<WorkerId>, Vec<WorkerId>) {
        match self.search.next(|n| self.faults.quorum(n)) {
            Next::Read { set, of } => (set, of),
            // It waits for a voter that was installed.
            Next::Found(found) => {
                let of = found.set.iter().copied().filter(|&w| w != self.me);
                (found.set.clone(), of.collect())
            }
        }
    }

    /// The voters to ask if another set is read from now on.
    fn next(&mut self) -> Vec<WorkerId> {
        let (set, of) = self.left();
        if set == self.reads {
            return Vec::new();
        }
        self.reads = set;
        self.quiet = 0;
        of
    }

    /// Takes `from`'s answer to a request that named the set `asked`.
    /// Returns the voters to ask next, if it leads to another set. A set
    /// that a move made counts only if it is known, or lies before one that
    /// is, or by moves from one that is, each signed by a quorum of the set
    /// before.
    pub fn handle(
        &mut self,
        from: WorkerId,
        asked: &[WorkerId],
        answer: RecoveryAnswer,
        instance: &Instance,
        scheme: Scheme,
    ) -> Vec<WorkerId> {
        if !answer.from().is_empty() {
            let known = self.search.sets();
            let wider = |s: &&[WorkerId]| precedes(s, &answer.set);
            let behind = known.iter().any(|s| precedes(&answer.set, s));
            let same = known.contains(&answer.set.as_slice());
            let moves = &answer.moving.moves;
            let leads = known.iter().filter(|s| wider(s)).any(|set| {
                let first = moves.iter().position(|m| m.from == *set);
                let to = first.map(|i| follow(&moves[i..], set, instance, self.faults, scheme));
                to == Some(Ok(answer.set.clone()))
            });
            if !same && !leads && !behind {
                return Vec::new();
            }
        }
        let resolved = answer.resolved;
        let copy = answer;
        self.search.take(from, asked, Answer { resolved, copy });
        if self.done().is_some() {
            return Vec::new();
        }
        self.next()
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

    /// The state to take, once enough voters answered.
    pub fn done(&self) -> Option<Recovered> {
        let Next::Found(found) = self.search.next(|n| self.faults.quorum(n)) else {
            return None;
        };
        let read = || self.search.copies();
        match found.basis {
            // Voters pinned to nothing say that no move made the set. One
            // pinned to another says that a move did.
            Basis::Installed if found.copies.is_empty() && read().any(|a| !a.set.is_empty()) => {
                return None;
            }
            Basis::Installed | Basis::Outside => {}
            Basis::Sealed | Basis::Awaiting => return None,
        }
        let (mut floor, mut version) = (Stamp::default(), 0);
        let mut recorded: BTreeMap<WorkerId, Incarnation> = BTreeMap::new();
        for a in read() {
            for &(w, inc) in &a.recorded {
                let known = recorded.entry(w).or_default();
                *known = (*known).max(inc);
            }
            floor = floor.max(a.durable.highest);
            version = version.max(a.durable.version);
        }
        // A voter that was read for several sets has one word, its newest:
        // its epochs only grow, and a release is never taken back.
        let mut said: BTreeMap<WorkerId, &VoterDurable> = BTreeMap::new();
        for (w, a) in &found.copies {
            let newest = said.entry(*w).or_insert(&a.durable);
            let age = |d: &VoterDurable| (d.highest, d.released);
            if age(&a.durable) > age(newest) {
                *newest = &a.durable;
            }
        }
        let open: Vec<Vec<Tenure>> = said.values().map(|d| d.open_tenures()).collect();
        let words: Vec<Word<'_>> = (said.values().zip(&open))
            .map(|(d, open)| Word {
                vote: d.vote(),
                released: d.released,
                open,
            })
            .collect();
        let missing = found.set.len().saturating_sub(words.len());
        let held = may_be_held(&words, missing, self.faults.quorum(found.set.len()));
        // It votes only above every epoch it read, and cannot tell whether
        // it voted for one of those before the loss.
        let mut durable = VoterDurable::default().raised(floor, &held);
        durable.version = version;
        for o in &mut durable.open {
            o.signs = false;
        }
        let mut moving = MoveDurable::default();
        for a in read().filter(|a| a.set == found.set) {
            if a.moving.moves.len() > moving.moves.len() {
                moving.moves.clone_from(&a.moving.moves);
            }
        }
        for (_, a) in &found.copies {
            moving.promised = moving.promised.max(a.moving.promised);
            if a.moving.sealed.as_ref().map(|s| s.0) > moving.sealed.as_ref().map(|s| s.0) {
                moving.sealed.clone_from(&a.moving.sealed);
            }
        }
        Some(Recovered {
            durable,
            moving,
            set: found.set,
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
    use super::super::MoveCertificate;
    use super::*;

    /// The voters `me` must hear of `set`, which nobody used, to recover.
    fn needed(set: &[WorkerId], me: WorkerId) -> Option<usize> {
        let (mut r, ask) = VoterRecovery::start(me, set.to_vec(), set, Faults::Crash, 1);
        for (n, &w) in ask.iter().enumerate() {
            let answer = RecoveryAnswer {
                resolved: true,
                durable: VoterDurable::default(),
                moving: MoveDurable::default(),
                set: Vec::new(),
                awaits: Vec::new(),
                recorded: Vec::new(),
            };
            r.handle(w, set, answer, &Instance::default(), Scheme::ED25519);
            if r.done().is_some() {
                return Some(n + 1);
            }
        }
        None
    }

    #[test]
    fn a_voter_reads_enough_others_that_every_quorum_holds_one() {
        assert_eq!(needed(&[1], 1), None);
        assert_eq!(needed(&[1, 2], 1), Some(1));
        assert_eq!(needed(&[1, 2, 3], 1), Some(2));
        assert_eq!(needed(&[1, 2, 3, 4, 5], 1), Some(3));
        // One outside the set reads it as well.
        assert_eq!(needed(&[2, 3, 4], 1), Some(2));
        assert_eq!(needed(&[2], 1), Some(1));
    }

    /// Voter 3 reads voter 1 for the set before the move and for the one
    /// after it, and voter 2, which voted for the holder, once: voter 1
    /// counts once, so the epoch may be held with the vote that voter 3
    /// forgot.
    #[test]
    fn a_voter_that_was_read_twice_counts_once() {
        let holder = super::super::Holder {
            worker: 10,
            incarnation: 1,
        };
        let token = Stamp {
            epoch: 2,
            sequence: 0,
        };
        let answer = |durable: VoterDurable| RecoveryAnswer {
            resolved: true,
            durable,
            moving: moved(),
            set: vec![1, 2, 3],
            awaits: Vec::new(),
            recorded: Vec::new(),
        };
        let voted = VoterDurable {
            highest: token,
            holder: Some(holder),
            ..VoterDurable::default()
        };
        let mut r = of_moved();
        let (old, new) = (vec![1, 2], vec![1, 2, 3]);
        for (from, asked, durable) in [
            (1, &old, VoterDurable::default()),
            (1, &new, VoterDurable::default()),
            (2, &new, voted),
        ] {
            let (instance, scheme) = (Instance::default(), Scheme::ED25519);
            r.handle(from, asked, answer(durable), &instance, scheme);
        }
        let done = r.done().expect("two of three voters answered");
        assert_eq!(done.durable.highest, token);
        let held: Vec<Tenure> = done.durable.open_tenures();
        assert_eq!(held, [Tenure { token, holder }]);
    }

    /// The move from `{1, 2}` to `{1, 2, 3}`, as a voter it installed keeps
    /// it: a recovery that was told of the new set does not check it.
    fn moved() -> MoveDurable {
        MoveDurable {
            moves: vec![MoveCertificate {
                from: vec![1, 2],
                to: vec![1, 2, 3],
                ballot: Ballot { round: 4, mover: 1 },
                seals: Vec::new(),
            }],
            ..MoveDurable::default()
        }
    }

    /// The recovery of voter 3, told that the hold moved to `{1, 2, 3}`.
    fn of_moved() -> VoterRecovery {
        let (mut r, _) = VoterRecovery::start(3, vec![1, 2, 3], &[1, 2, 3], Faults::Crash, 1);
        r.name(&[1, 2, 3], &[1, 2]);
        r
    }

    /// A voter that missed a move's install still belongs to the old set:
    /// what it promised and sealed there is nothing to the new set, whose
    /// recovering voter would refuse every grant for it.
    #[test]
    fn a_recovery_takes_no_freeze_of_another_set() {
        let (two, three) = (vec![1, 2], vec![1, 2, 3]);
        let ballot = super::super::Ballot { round: 4, mover: 1 };
        let answer = |set: &Vec<WorkerId>, moving| RecoveryAnswer {
            resolved: true,
            durable: VoterDurable::default(),
            moving,
            set: set.clone(),
            awaits: Vec::new(),
            recorded: Vec::new(),
        };
        let behind = MoveDurable {
            promised: ballot,
            sealed: Some((ballot, three.clone())),
            moves: Vec::new(),
        };
        let of_three = MoveDurable {
            moves: moved().moves,
            ..behind.clone()
        };
        let instance = Instance::default();
        for (set, held) in [(&two, behind), (&three, of_three)] {
            let taken = *set == three;
            let mut r = of_moved();
            r.handle(1, &three, answer(set, held), &instance, Scheme::ED25519);
            let other = answer(&three, moved());
            r.handle(2, &three, other, &instance, Scheme::ED25519);
            let moving = r.done().expect("recovered").moving;
            assert_eq!(moving.frozen(), taken, "{set:?}");
            assert_eq!(moving.sealed.is_some(), taken, "{set:?}");
        }
    }

    /// Voter 1 of `{0, 1, 2}` reads both others: with 0 out of reach, it
    /// may end only while 2 has not answered, and once 2 has, it cannot
    /// until 0 is back.
    #[test]
    fn a_recovery_that_waits_only_for_voters_out_of_reach_cannot_end() {
        let set = vec![0, 1, 2];
        let (mut r, _) = VoterRecovery::start(1, set.clone(), &set, Faults::Crash, 1);
        let reaches = |w: WorkerId| w != 0;
        assert!(r.may_end(reaches));
        let answer = RecoveryAnswer {
            resolved: true,
            durable: VoterDurable::default(),
            moving: MoveDurable::default(),
            set: Vec::new(),
            awaits: Vec::new(),
            recorded: Vec::new(),
        };
        r.handle(
            2,
            &set,
            answer.clone(),
            &Instance::default(),
            Scheme::ED25519,
        );
        assert_eq!(r.done(), None);
        assert!(!r.may_end(reaches));
        assert!(r.may_end(|_| true));
        r.handle(0, &set, answer, &Instance::default(), Scheme::ED25519);
        assert!(r.may_end(|_| false), "it has ended");
    }

    /// Voters that missed the install know no floor of the new set: one that
    /// recovers from them alone would grant epochs that the old set did. It
    /// waits for one that was installed. Voters pinned to nothing say that
    /// no move made the set, and that no quorum belonged to it.
    #[test]
    fn a_recovery_waits_for_a_voter_of_the_set() {
        let (two, three) = (vec![1, 2], vec![1, 2, 3]);
        let answer = |set: &[WorkerId]| RecoveryAnswer {
            resolved: true,
            durable: VoterDurable::default(),
            moving: match set.len() {
                3 => moved(),
                _ => MoveDurable::default(),
            },
            set: set.to_vec(),
            awaits: Vec::new(),
            recorded: Vec::new(),
        };
        let instance = Instance::default();
        let mut r = of_moved();
        for voter in [1, 2] {
            r.handle(voter, &three, answer(&two), &instance, Scheme::ED25519);
        }
        assert_eq!(r.done(), None);
        r.handle(2, &three, answer(&three), &instance, Scheme::ED25519);
        assert_eq!(r.done().expect("recovered").set, three);
        let (mut r, _) = VoterRecovery::start(3, three.clone(), &three, Faults::Crash, 1);
        for voter in [1, 2] {
            r.handle(voter, &three, answer(&[]), &instance, Scheme::ED25519);
        }
        assert!(r.done().expect("recovered").set.is_empty());
    }

    /// Voter 1 alone voted on `{1, 2, 3}`, as far as anyone tells voter 3,
    /// which lost its state. A vote proves no quorum, so voter 3 takes the
    /// set only if placement still gives it, or once 2 votes on it too.
    #[test]
    fn a_recovery_completes_no_stray_first_set() {
        let first = vec![1, 2, 3];
        let vote = super::super::Holder {
            worker: 7,
            incarnation: 1,
        };
        let answer = |set: &[WorkerId]| RecoveryAnswer {
            resolved: true,
            durable: VoterDurable {
                highest: Stamp {
                    epoch: 5,
                    sequence: 0,
                },
                holder: (!set.is_empty()).then_some(vote),
                ..VoterDurable::default()
            },
            moving: MoveDurable::default(),
            set: set.to_vec(),
            awaits: Vec::new(),
            recorded: Vec::new(),
        };
        let reads = |placed: &[WorkerId], two: &[WorkerId]| {
            let (mut r, _) = VoterRecovery::start(3, first.clone(), placed, Faults::Crash, 1);
            for (voter, set) in [(1, &first[..]), (2, two)] {
                let answer = answer(set);
                r.handle(voter, &first, answer, &Instance::default(), Scheme::ED25519);
            }
            assert_eq!(r.is_stuck(), r.done().is_none());
            r.done().map(|found| found.set)
        };
        assert_eq!(reads(&[2, 3, 4], &[]), None);
        assert_eq!(reads(&first, &[]), Some(first.clone()));
        assert_eq!(reads(&[2, 3, 4], &first), Some(first.clone()));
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
