//! The scenarios: the executions that reviews found against the earlier
//! designs (see [`outcome_model`](crate::outcome_model) for each as it
//! broke them), and the grounds of the plants.

use super::*;

impl DecreeModel {
    fn scenario(stems: Vec<Set>, rank: Vec<u8>, replicas: usize) -> Self {
        Self {
            stems,
            rank,
            replicas,
            mortal: 0,
            amnesiac: 0,
            returning: 0,
            resolvers: 1,
            rounds: 2,
            eager: false,
            faults: 0,
            kinds: Faults::Both,
            clients: vec![0, 1],
            live: true,
            flaps: 0,
            mutant: DecreeMutant::None,
        }
    }

    /// A first set that shrinks, both first uses and no round: five
    /// replicas at 0, of which 4 and 5 may die, and three at 1.
    ///
    /// It exercises the transfer of rule 7 where read quorums at 0 are
    /// three of five, and the `used` notice of rule 9. What a set of five
    /// adds over the smaller scenarios is that quorum arithmetic, which the
    /// first ballot alone exercises.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn shrinking() -> Self {
        Self {
            rounds: 0,
            ..Self::shrinking_deep()
        }
    }

    /// A first set that shrinks: five workers with five replicas, a first
    /// use at 0 on 3, 4 and 5, which may die, and a stem of 1, 2 and 3.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn shrinking_deep() -> Self {
        Self {
            mortal: bit(4) | bit(5),
            ..Self::scenario(vec![0b11_1110, 0b1110], vec![3, 4, 5, 1, 2], 5)
        }
    }

    /// A member that enters a first set without reading it, both first
    /// uses and no round: 1 and 2 may complete a first use at 0 and die,
    /// the stem drops them, then takes in 6.
    ///
    /// It exercises rule 7's reach-back over the region, from 2 down to
    /// 0, and the completion's wait for the region's lifetimes, and it
    /// finds the plant WaitsForTheDead. Both are decided by each change's
    /// phase 1 and its completion, which no round changes.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn lazy_entry() -> Self {
        Self {
            rounds: 0,
            ..Self::lazy_entry_deep()
        }
    }

    /// A member that enters a first set without reading it: 1 and 2 may
    /// complete a first use at 0 and die; the stem drops them, then takes
    /// in 6.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn lazy_entry_deep() -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b111_1000],
                vec![1, 2, 3, 4, 6, 5],
                3,
            )
        }
    }

    /// A stray first use met by a freeze, with one client and one round:
    /// the first set is {1, 2, 3} at 0 and {1, 2, 4} at 1.
    ///
    /// It exercises the freeze and the stray as a vote (rule 7) and a
    /// round that reads it (rule 8). A second round at one epoch is a
    /// refused resolver bidding again, plain Paxos, searched in
    /// [`Self::rivals`].
    /// One client asks at 0, and again at each newer epoch as soon as a
    /// member answers with it, while its requests at 0 still in flight
    /// are handled as any other: so a first use at 1 runs beside votes at
    /// 0. What one client cannot reach is a first use at 1 after every
    /// member of `S_0` voted at 0, since one of them answered with the
    /// newer epoch instead: [`Self::stray_both`] reaches that.
    pub fn stray() -> Self {
        Self {
            clients: vec![0],
            rounds: 1,
            ..Self::stray_deep()
        }
    }

    /// [`Self::stray`] with both first uses and no round: a first use at 1
    /// beside one at 0 that every member of `S_0` may vote for. Rounds are
    /// [`Self::stray`]'s.
    pub fn stray_both() -> Self {
        Self {
            rounds: 0,
            ..Self::stray_deep()
        }
    }

    /// A stray first use met by a freeze: the first set is {1, 2, 3} at
    /// 0 and {1, 2, 4} at 1.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn stray_deep() -> Self {
        Self::scenario(vec![0b1110, 0b1_1110], vec![1, 2, 4, 3], 3)
    }

    /// Two newcomers win places in the first set, with one client and one
    /// round: {1, 2} at 0, {3, 4, 1} at 1, and newcomer 3 may die.
    ///
    /// It exercises phase 1 of the change and its push to newcomers (rule
    /// 7), and finds the plants SkipPush and NoPromise: each needs only a
    /// vote at 0 that the change must carry to a newcomer, and a first use
    /// at 1 or a round to vote against it.
    /// One client asks at 0, and again at each newer epoch as soon as a
    /// member answers with it, while its requests at 0 still in flight
    /// are handled as any other: so a first use at 1 runs beside votes at
    /// 0. What one client cannot reach is a first use at 1 after every
    /// member of `S_0` voted at 0, since one of them answered with the
    /// newer epoch instead: [`Self::growth_both`] reaches that.
    pub fn growth() -> Self {
        Self {
            clients: vec![0],
            rounds: 1,
            ..Self::growth_deep()
        }
    }

    /// [`Self::growth`] with both first uses and no round: a first use at 1
    /// beside one at 0 that every member of `S_0` may vote for. Rounds are
    /// [`Self::growth`]'s.
    pub fn growth_both() -> Self {
        Self {
            rounds: 0,
            ..Self::growth_deep()
        }
    }

    /// Two newcomers win places in the first set: {1, 2} at 0, {3, 4, 1}
    /// at 1, and newcomer 3 may die.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn growth_deep() -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// [`Self::growth`] where newcomer 4 may start again without its
    /// state, with both first uses and one round.
    ///
    /// It exercises a lifetime that lost its state, which answers nothing
    /// (rule 8) and counts out of the completion (rule 7). A second round
    /// at one epoch is a refused resolver bidding again, plain Paxos,
    /// searched in [`Self::rivals`].
    pub fn growth_lost() -> Self {
        Self {
            rounds: 1,
            ..Self::growth_lost_deep()
        }
    }

    /// [`Self::growth`] where newcomer 4 may start again without its state.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn growth_lost_deep() -> Self {
        Self {
            amnesiac: bit(4),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// A growth from {1, 2, 3} at 0 to {4, 5, 1} at 1, where 3 may die,
    /// with both first uses and no round.
    ///
    /// It exercises the transfer of rule 7 with read quorums of two of
    /// three on both sides and two newcomers. What first sets of three add
    /// over [`Self::growth`] is that quorum arithmetic, which the first
    /// ballot alone exercises.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn growth_wide() -> Self {
        Self {
            rounds: 0,
            ..Self::growth_wide_deep()
        }
    }

    /// A growth from {1, 2, 3} at 0 to {4, 5, 1} at 1, where 3 may die.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn growth_wide_deep() -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3)
        }
    }

    /// A round beside a completion, with one client and one round: {1, 2}
    /// at 0, {3, 4, 2} at 1, and 1, which a stray may reach alone, may
    /// die.
    ///
    /// It exercises a round at 1 that reads back to 0 for the vote of 1
    /// (rule 8) while the change completes (rule 7).
    /// One client asks at 0, and again at each newer epoch as soon as a
    /// member answers with it, while its requests at 0 still in flight
    /// are handled as any other: so a first use at 1 runs beside votes at
    /// 0. What one client cannot reach is a first use at 1 after every
    /// member of `S_0` voted at 0, since one of them answered with the
    /// newer epoch instead: [`Self::straddle_both`] reaches that.
    pub fn straddle() -> Self {
        Self {
            clients: vec![0],
            rounds: 1,
            ..Self::straddle_deep()
        }
    }

    /// [`Self::straddle`] with both first uses and no round: a first use at 1
    /// beside one at 0 that every member of `S_0` may vote for. Rounds are
    /// [`Self::straddle`]'s.
    pub fn straddle_both() -> Self {
        Self {
            rounds: 0,
            ..Self::straddle_deep()
        }
    }

    /// A round beside a completion: {1, 2} at 0, {3, 4, 2} at 1, and 1,
    /// which a stray may reach alone, may die.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn straddle_deep() -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 2, 1], 3)
        }
    }

    /// [`Self::straddle`] as the review wrote it, {1, 2, 3} at 0 and {2,
    /// 4, 5} at 1, with both first uses and no round.
    ///
    /// It exercises the transfer of rule 7 over first sets of three that
    /// share one member. The round beside the completion is
    /// [`Self::straddle`]'s; what the wider sets add is quorum arithmetic,
    /// which the first ballot alone exercises.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn straddle_wide() -> Self {
        Self {
            rounds: 0,
            ..Self::straddle_wide_deep()
        }
    }

    /// [`Self::straddle`] as the review wrote it: {1, 2, 3} at 0, {2, 4,
    /// 5} at 1.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn straddle_wide_deep() -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 2, 3, 1], 3)
        }
    }

    /// Two resolvers at once with round messages lost or delivered twice,
    /// on first sets of two: {1, 2} at 0, {3, 4} at 1, one first use, at
    /// 0, and nobody dies.
    ///
    /// It exercises two ballots at one epoch with one lost or doubled
    /// message: phases 1 and 2 of rule 8 over `S_1`, plain Paxos. The
    /// first use may reach 1 alone before the change and go on at 1,
    /// where both 3 and 4 hold it and may start a round. A death of 1
    /// only changes what epoch 0 shows, which [`Self::straddle`] searches.
    pub fn rivals(faults: u8, kinds: Faults) -> Self {
        Self {
            replicas: 2,
            mortal: 0,
            ..Self::rivals_deep(faults, kinds)
        }
    }

    /// Two resolvers at once on [`Self::straddle`], with round messages
    /// lost or delivered twice, and one first use, at 0.
    ///
    /// The one first use is enough for rival rounds: it may reach 1 alone
    /// before the change, and once a member of 1 answers it with its newer
    /// epoch it goes on at 1, where both members that hold it may start a
    /// round, each reading back to 0 for the vote of 1 before or after 1
    /// dies. A second first use, at 1, would bring only the same value
    /// again, by a second way in.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn rivals_deep(faults: u8, kinds: Faults) -> Self {
        Self {
            resolvers: 2,
            faults,
            kinds,
            clients: vec![0],
            ..Self::straddle_deep()
        }
    }

    /// A round with an answer lost beside a death: {1, 2, 3} at 0, {4, 3,
    /// 2} at 1, 1 may die, one first use, at 1, and one round, one of
    /// whose answers may be lost.
    ///
    /// It exercises a round that survives a lost answer (rule 8). The
    /// vote after the report that the review found, a stray at 0 that a
    /// member votes for after it reported, is what the report's promise
    /// stops: the plant NoPromise, found in [`Self::growth`], which has
    /// the stray.
    pub fn late() -> Self {
        Self {
            clients: vec![1],
            ..Self::late_deep()
        }
    }

    /// A vote after the report: {1, 2, 3} at 0, {4, 3, 2} at 1, 1 may die,
    /// and one answer may be lost.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn late_deep() -> Self {
        Self {
            mortal: bit(1),
            rounds: 1,
            faults: 1,
            kinds: Faults::Lost,
            ..Self::scenario(vec![0b1110, 0b1_1110], vec![4, 3, 2, 1], 3)
        }
    }

    /// Stems past an epoch whose first set lost its votes, with both
    /// first uses and no round: 1 and 2 may complete a first use at 0 and
    /// die before they report; the stem drops them, then takes in 6 and 7.
    ///
    /// It exercises rule 13: votes dropped below a settled first ballot,
    /// and three epochs of decrees over first sets that die. Both are the
    /// first ballots' and the completions', which no round changes.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn pruned() -> Self {
        Self {
            rounds: 0,
            ..Self::pruned_deep()
        }
    }

    /// Stems past an epoch whose first set lost its votes: 1 and 2 may
    /// complete a first use at 0 and die before they report; the stem
    /// drops them, then takes in 6 and 7.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn pruned_deep() -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b1111_1000],
                vec![1, 2, 3, 6, 7, 4, 5],
                3,
            )
        }
    }

    /// A member that lost its state, with one client and one round: {1,
    /// 2} at 0, {3, 4, 1} at 1; 1 may start again without its state, and
    /// 2 may die.
    ///
    /// It exercises a later start that answers nothing (rules 7 and 8),
    /// and finds the plant LostStateAnswers, which needs a round to ask the
    /// lifetime that lost its state.
    /// One client asks at 0, and again at each newer epoch as soon as a
    /// member answers with it, while its requests at 0 still in flight
    /// are handled as any other: so a first use at 1 runs beside votes at
    /// 0. What one client cannot reach is a first use at 1 after every
    /// member of `S_0` voted at 0, since one of them answered with the
    /// newer epoch instead: [`Self::amnesia_both`] reaches that.
    pub fn amnesia() -> Self {
        Self {
            clients: vec![0],
            rounds: 1,
            ..Self::amnesia_deep()
        }
    }

    /// [`Self::amnesia`] with both first uses and no round: a first use at 1
    /// beside one at 0 that every member of `S_0` may vote for. Rounds are
    /// [`Self::amnesia`]'s.
    pub fn amnesia_both() -> Self {
        Self {
            rounds: 0,
            ..Self::amnesia_deep()
        }
    }

    /// A member that lost its state: {1, 2} at 0, {3, 4, 1} at 1; 1 may
    /// start again without its state, and 2 may die.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn amnesia_deep() -> Self {
        Self {
            amnesiac: bit(1),
            mortal: bit(2),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// [`Self::amnesia`] as the review wrote it, {1, 2, 3} at 0 and {4,
    /// 5, 1} at 1, with both first uses and no round.
    ///
    /// It exercises a lost state among first sets of three. The round that
    /// asks it is [`Self::amnesia`]'s; what the wider sets add is quorum
    /// arithmetic, which the first ballot alone exercises.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn amnesia_wide() -> Self {
        Self {
            rounds: 0,
            ..Self::amnesia_wide_deep()
        }
    }

    /// [`Self::amnesia`] as the review wrote it: {1, 2, 3} at 0, {4, 5,
    /// 1} at 1.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn amnesia_wide_deep() -> Self {
        Self {
            amnesiac: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3)
        }
    }

    /// Lifetimes counted out come back with their state, with one client
    /// and one round: {1, 2} at 0, {3, 4} at 1, and the change drops 1 and
    /// 2, which membership may declare dead while they run.
    ///
    /// It exercises a read set at 0 that is no read quorum, and a round
    /// that reads back to 0 through the lifetimes that came back (rule 8),
    /// and finds the plant StopsAtUnsettled.
    /// One client asks at 0, and again at each newer epoch as soon as a
    /// member answers with it, while its requests at 0 still in flight
    /// are handled as any other: so a first use at 1 runs beside votes at
    /// 0. What one client cannot reach is a first use at 1 after every
    /// member of `S_0` voted at 0, since one of them answered with the
    /// newer epoch instead: [`Self::returning_both`] reaches that.
    pub fn returning() -> Self {
        Self {
            clients: vec![0],
            rounds: 1,
            ..Self::returning_deep()
        }
    }

    /// [`Self::returning`] with both first uses and no round: a first use at 1
    /// beside one at 0 that every member of `S_0` may vote for. Rounds are
    /// [`Self::returning`]'s.
    pub fn returning_both() -> Self {
        Self {
            rounds: 0,
            ..Self::returning_deep()
        }
    }

    /// Lifetimes counted out come back with their state: {1, 2} at 0,
    /// {3, 4} at 1, and the change drops 1 and 2, which membership may
    /// declare dead while they run. Where both are counted out, the read
    /// set at 0 is no read quorum, and a round reads back to 0.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn returning_deep() -> Self {
        Self {
            returning: bit(1) | bit(2),
            ..Self::scenario(vec![0b110, 0b1_1000], vec![3, 4, 1, 2], 2)
        }
    }

    /// One lifetime of three counted out, with no round: {1, 2, 3} at 0,
    /// {3, 4, 2} at 1, and the change drops 1.
    ///
    /// It exercises an out set of one beside read quorums of two of three
    /// (rule 7). The rounds that its larger world runs where the transfer
    /// gives the value are [`Self::eager_growth`]'s.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn one_returning() -> Self {
        Self {
            rounds: 0,
            ..Self::one_returning_deep()
        }
    }

    /// One lifetime of three counted out: {1, 2, 3} at 0, {3, 4, 2} at 1,
    /// the change drops 1, and members run rounds also where the transfer
    /// gives them the value.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn one_returning_deep() -> Self {
        Self {
            returning: bit(1),
            eager: true,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100], vec![3, 4, 2, 1], 3)
        }
    }

    /// [`Self::one_returning`] where 3 may die as well, with no round.
    ///
    /// It exercises an out set of one beside a death in both first sets.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn one_returning_mortal() -> Self {
        Self {
            rounds: 0,
            ..Self::one_returning_mortal_deep()
        }
    }

    /// [`Self::one_returning`] where 3 may die as well.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn one_returning_mortal_deep() -> Self {
        Self {
            mortal: bit(3),
            ..Self::one_returning_deep()
        }
    }

    /// A push that counts as taken while its receiver runs: first sets
    /// {1}, {4} and {1}; 4 may be declared dead, and the change to 2 drops
    /// it.
    pub fn unreached() -> Self {
        Self {
            returning: bit(4),
            rounds: 3,
            ..Self::scenario(vec![0b10, 0b1_0010, 0b10], vec![4, 1], 1)
        }
    }

    /// An unreached receiver beside an out set: {1, 2, 3} at 0, {4, 2, 3}
    /// at 1, {2, 3} at 2; 1 and 4 may be declared dead.
    ///
    /// Searched only by the deep check, as far as the cap: no smaller
    /// form finishes, with one client, without rounds or with one worker
    /// that returns. Its parts are searched apart: the unreached receiver
    /// in [`Self::unreached`], the out set in [`Self::out_push`], and the
    /// region they meet in in [`Self::reach_back`]; and the execution in
    /// which they meet with a death is the replay of
    /// [`Self::out_and_unreached`].
    pub fn unreached_out_deep() -> Self {
        Self {
            returning: bit(1) | bit(4),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100, 0b1100], vec![4, 1, 2, 3], 3)
        }
    }

    /// A first set of four, whose write quorum is three and read quorum
    /// two, with no round: {1, 2, 3, 4} at 0, {3, 4} at 1, and 1 and 2 may
    /// be declared dead and come back.
    ///
    /// It exercises the transfer of rule 7 where the reports are a write
    /// quorum, with one counted out, or a read quorum and no write quorum,
    /// with both. Both cases are decided by the first ballot.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn four() -> Self {
        Self {
            rounds: 0,
            ..Self::four_deep()
        }
    }

    /// A first set of four, whose write quorum is three and read quorum
    /// two: {1, 2, 3, 4} at 0, {3, 4} at 1, and 1 and 2 may be declared
    /// dead and come back.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn four_deep() -> Self {
        Self {
            returning: bit(1) | bit(2),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1_1110, 0b1_1000], vec![1, 2, 3, 4], 4)
        }
    }

    /// A first use whose `used` notice lets its votes go, with both first
    /// uses and no round: {1, 2, 3} at 0, {4, 5, 1} at 1.
    ///
    /// It exercises the `used` notice and pushes of the decision (rule 9),
    /// and finds the plant DecisionUnsaid: a decision dropped from a push
    /// is a second value at the first ballot of 1, which needs no round.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn notice() -> Self {
        Self {
            rounds: 0,
            ..Self::notice_deep()
        }
    }

    /// A first use whose `used` notice lets its votes go: {1, 2, 3} at 0,
    /// {4, 5, 1} at 1.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn notice_deep() -> Self {
        Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3)
    }

    /// An out set beside unreached receivers and a death: {1, 2, 3} at 0,
    /// {4, 5, 2} at 1, {1, 3} at 2. 3, 4 and 5 may be declared dead and
    /// come back, and 2 may die. The change to 2 reads back over epochs 0
    /// and 1, and settles the key.
    ///
    /// Too large to search in full: its execution runs as a replay, and
    /// [`Self::reach_back`] stands in for it in the search.
    pub fn out_and_unreached() -> Self {
        Self {
            mortal: bit(2),
            returning: bit(3) | bit(4) | bit(5),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b11_0110, 0b1010], vec![4, 5, 2, 1, 3], 3)
        }
    }

    /// A key relayed over three first sets of one: {1} at 0, {2} at 1 and
    /// {3} at 2.
    pub fn relay() -> Self {
        Self {
            clients: vec![0, 2],
            ..Self::scenario(vec![0b10, 0b110, 0b1110], vec![3, 2, 1], 1)
        }
    }

    /// A change that reads back over an epoch left unsettled: first sets
    /// of one, {1} at 0, {4} at 1 and {3} at 2. Membership may declare 4
    /// dead while it runs, before 1's push reaches it, and the change to 2
    /// drops it, so the decree of the change to 1 names it as not reached
    /// and the first ballot of 1 is not settled. The change to 2 reads
    /// back to 0, where 1 voted for a first use, and 1 may die.
    ///
    /// It stands in for [`Self::out_and_unreached`], too large to search,
    /// for the plants of the region and of settling. Each of those changes
    /// only what a change computes over an epoch whose first ballot is not
    /// settled: which epochs a report holds, and when settling holds. Here
    /// that epoch is the smallest it can be: unsettled because its one
    /// receiver was not reached, beneath it a vote that a later change
    /// must find, and a first set at the new epoch that differs from the
    /// one voted for, so a wrong value is a second first set. With 1 dead,
    /// the read set at 0 is lost while the one at 1 is a read quorum, which
    /// is what settling without the region gets wrong. What it leaves to
    /// the replay of `out_and_unreached`: an out set and unreached
    /// receivers in one change, and first sets of three.
    pub fn reach_back() -> Self {
        Self {
            mortal: bit(1),
            returning: bit(4),
            clients: vec![0, 2],
            ..Self::scenario(vec![0b10, 0b1_0010, 0b1010], vec![4, 3, 1], 1)
        }
    }

    /// A push from an out set, with both first uses and no round: {1, 2,
    /// 3} at 0, {2, 3, 4} at 1, and 1, which a stray may reach, may be
    /// declared dead and pushes before the completion counts it out.
    ///
    /// It finds the plant OtherReadSet: a reply from outside the read sets
    /// changes the value the transfer computes, which the first ballot
    /// alone shows.
    /// No round runs: where the transfer leaves a member without the
    /// value, it waits, and the liveness check leaves that aside. Rounds
    /// read with rule 8 the same way whatever the first sets, and they are
    /// searched in [`Self::growth`], [`Self::straddle`], [`Self::stray`],
    /// [`Self::amnesia`] and [`Self::returning`].
    pub fn out_push() -> Self {
        Self {
            rounds: 0,
            ..Self::out_push_deep()
        }
    }

    /// A push from an out set: {1, 2, 3} at 0, {2, 3, 4} at 1, and 1,
    /// which a stray may reach, may be declared dead and pushes before the
    /// completion counts it out.
    ///
    /// It stands in for [`Self::one_returning`] for the plant of a reply
    /// from outside the read sets. That plant needs a lifetime of the out
    /// set to push its stray vote to a receiver before the completion
    /// counts it out, which needs only these sets and this one returning
    /// lifetime. `one_returning` adds rounds where the transfer already
    /// gives the value, which the plant does not read, and which grow the
    /// search past the cap.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn out_push_deep() -> Self {
        Self {
            returning: bit(1),
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100], vec![4, 2, 3, 1], 3)
        }
    }

    /// [`Self::growth`] with one first use, at 0, and members that run a
    /// round where the transfer already gives them the value: {1, 2} at 0,
    /// {3, 4, 1} at 1.
    ///
    /// It stands in for [`Self::one_returning`] for the plant of an answer
    /// before the decree. That plant needs a round at an epoch whose first
    /// ballot is settled, a read quorum of whose answers come before their
    /// members take the decree and vote, beside a value already chosen
    /// that the round then misses. Here the first use at 0 chooses {1, 2},
    /// the first ballot of 1 is settled, and an eager round at 1 reads two
    /// of {3, 4, 1}, the read quorum. `one_returning` adds a lifetime that
    /// returns, which the plant does not read, and which grows the search
    /// past the cap.
    pub fn eager_growth() -> Self {
        Self {
            eager: true,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// A worker that flaps beside a null change, with one first use, at
    /// 1, and one round: {1, 2} at 0, {3, 4} at 1 and 2, with the stem
    /// the same at 1 and 2. Membership may declare 1 and 2 dead while
    /// they run, and each may come back and be declared dead again, twice
    /// in all, so the first ballot of 1 may stay unsettled.
    ///
    /// It exercises the ground of a null change (rule 11): a comeback,
    /// since the decree before, of a lifetime of the region that decree
    /// lacks, where a worker comes back, is declared dead again and comes
    /// back again. It finds the plant NullWithoutComeback. At most one
    /// null change fits in three epochs, so the bound of one null change
    /// per comeback, which follows from that ground, is argued in "Why
    /// this holds" and not searched further.
    /// Null changes read decrees and comebacks, not first uses: the first
    /// use at 1 is there for the key to be used, and a stray at 0, which
    /// only adds a vote to the region, is [`Self::reach_back`]'s.
    pub fn flapping() -> Self {
        Self {
            clients: vec![1],
            ..Self::flapping_deep()
        }
    }

    /// A worker that flaps beside a null change: {1, 2} at 0, {3, 4} at
    /// 1 and 2, with the stem the same at 1 and 2. Membership may declare
    /// 1 and 2 dead while they run, and each may come back and be declared
    /// dead again, twice in all, so the first ballot of 1 may stay
    /// unsettled. The change to 2 is certified only for a comeback.
    ///
    /// What bounds null changes is that each needs a comeback since the
    /// decree before, of a lifetime of the region that decree lacks. At
    /// most one null change fits in three epochs: chains with more null
    /// changes in a row are not searched.
    ///
    /// The larger world: the deep check searches it only as far as the
    /// cap, which proves nothing past it.
    pub fn flapping_deep() -> Self {
        Self {
            returning: bit(1) | bit(2),
            flaps: 2,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b110, 0b1_1000, 0b1_1000], vec![3, 4, 1, 2], 2)
        }
    }
}
