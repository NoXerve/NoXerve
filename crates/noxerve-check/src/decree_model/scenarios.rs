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

    /// A first set that shrinks: five workers with five replicas, a first
    /// use at 0 on 3, 4 and 5, which may die, and a stem of 1, 2 and 3.
    pub fn shrinking() -> Self {
        Self {
            mortal: bit(4) | bit(5),
            ..Self::scenario(vec![0b11_1110, 0b1110], vec![3, 4, 5, 1, 2], 5)
        }
    }

    /// A member that enters a first set without reading it: 1 and 2 may
    /// complete a first use at 0 and die; the stem drops them, then takes
    /// in 6.
    pub fn lazy_entry() -> Self {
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

    /// A stray first use met by a freeze: the first set is {1, 2, 3} at
    /// 0 and {1, 2, 4} at 1.
    pub fn stray() -> Self {
        Self::scenario(vec![0b1110, 0b1_1110], vec![1, 2, 4, 3], 3)
    }

    /// Two newcomers win places in the first set: {1, 2} at 0, {3, 4, 1}
    /// at 1, and newcomer 3 may die.
    pub fn growth() -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// [`Self::growth`] where newcomer 4 may start again without its state.
    pub fn growth_lost() -> Self {
        Self {
            amnesiac: bit(4),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// A growth from {1, 2, 3} at 0 to {4, 5, 1} at 1, where 3 may die.
    pub fn growth_wide() -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3)
        }
    }

    /// A round beside a completion: {1, 2} at 0, {3, 4, 2} at 1, and 1,
    /// which a stray may reach alone, may die.
    pub fn straddle() -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 2, 1], 3)
        }
    }

    /// [`Self::straddle`] as the review wrote it: {1, 2, 3} at 0, {2, 4,
    /// 5} at 1.
    pub fn straddle_wide() -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 2, 3, 1], 3)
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
    pub fn rivals(faults: u8, kinds: Faults) -> Self {
        Self {
            resolvers: 2,
            faults,
            kinds,
            clients: vec![0],
            ..Self::straddle()
        }
    }

    /// A vote after the report: {1, 2, 3} at 0, {4, 3, 2} at 1, 1 may die,
    /// and one answer may be lost.
    pub fn late() -> Self {
        Self {
            mortal: bit(1),
            rounds: 1,
            faults: 1,
            kinds: Faults::Lost,
            ..Self::scenario(vec![0b1110, 0b1_1110], vec![4, 3, 2, 1], 3)
        }
    }

    /// Stems past an epoch whose first set lost its votes: 1 and 2 may
    /// complete a first use at 0 and die before they report; the stem
    /// drops them, then takes in 6 and 7.
    pub fn pruned() -> Self {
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

    /// A member that lost its state: {1, 2} at 0, {3, 4, 1} at 1; 1 may
    /// start again without its state, and 2 may die.
    pub fn amnesia() -> Self {
        Self {
            amnesiac: bit(1),
            mortal: bit(2),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3)
        }
    }

    /// [`Self::amnesia`] as the review wrote it: {1, 2, 3} at 0, {4, 5,
    /// 1} at 1.
    pub fn amnesia_wide() -> Self {
        Self {
            amnesiac: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3)
        }
    }

    /// Lifetimes counted out come back with their state: {1, 2} at 0,
    /// {3, 4} at 1, and the change drops 1 and 2, which membership may
    /// declare dead while they run. Where both are counted out, the read
    /// set at 0 is no read quorum, and a round reads back to 0.
    pub fn returning() -> Self {
        Self {
            returning: bit(1) | bit(2),
            ..Self::scenario(vec![0b110, 0b1_1000], vec![3, 4, 1, 2], 2)
        }
    }

    /// One lifetime of three counted out: {1, 2, 3} at 0, {3, 4, 2} at 1,
    /// the change drops 1, and members run rounds also where the transfer
    /// gives them the value.
    pub fn one_returning() -> Self {
        Self {
            returning: bit(1),
            eager: true,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100], vec![3, 4, 2, 1], 3)
        }
    }

    /// [`Self::one_returning`] where 3 may die as well.
    pub fn one_returning_mortal() -> Self {
        Self {
            mortal: bit(3),
            ..Self::one_returning()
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
    pub fn unreached_out() -> Self {
        Self {
            returning: bit(1) | bit(4),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100, 0b1100], vec![4, 1, 2, 3], 3)
        }
    }

    /// A first set of four, whose write quorum is three and read quorum
    /// two: {1, 2, 3, 4} at 0, {3, 4} at 1, and 1 and 2 may be declared
    /// dead and come back.
    pub fn four() -> Self {
        Self {
            returning: bit(1) | bit(2),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1_1110, 0b1_1000], vec![1, 2, 3, 4], 4)
        }
    }

    /// A first use whose `used` notice lets its votes go: {1, 2, 3} at 0,
    /// {4, 5, 1} at 1.
    pub fn notice() -> Self {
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
    pub fn out_push() -> Self {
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

    /// A worker that flaps beside a null change: {1, 2} at 0, {3, 4} at
    /// 1 and 2, with the stem the same at 1 and 2. Membership may declare
    /// 1 and 2 dead while they run, and each may come back and be declared
    /// dead again, twice in all, so the first ballot of 1 may stay
    /// unsettled. The change to 2 is certified only for a comeback.
    ///
    /// It stands for every worker that flaps: what bounds null changes is
    /// that each needs a comeback since the decree before, of a lifetime
    /// of the region that decree lacks, and two comebacks of one worker
    /// are enough to show that a second comes to no second null change
    /// unless a decree came between. Chains longer than three epochs, with
    /// more null changes in a row, are not searched.
    pub fn flapping() -> Self {
        Self {
            returning: bit(1) | bit(2),
            flaps: 2,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b110, 0b1_1000, 0b1_1000], vec![3, 4, 1, 2], 2)
        }
    }
}
