//! The scenarios: each an execution that a review found, or a plant's
//! ground.

use super::*;

impl OutcomeModel {
    fn scenario(stems: Vec<Set>, rank: Vec<u8>, replicas: usize, rules: Rules) -> Self {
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
            prunes: true,
            clients: vec![0, 1],
            live: true,
            faults_first: false,
            rules,
            mutant: OutcomeMutant::None,
        }
    }

    /// A first set that shrinks. Five workers with five replicas: a first
    /// use at 0 completes on workers 3, 4 and 5, which then die, and the
    /// stem keeps 1, 2 and 3. Under the first design, 1 and 2 were in the
    /// first set at 0, count as resolved, and take a second first use.
    pub fn shrinking(rules: Rules) -> Self {
        Self {
            mortal: bit(4) | bit(5),
            ..Self::scenario(vec![0b11_1110, 0b1110], vec![3, 4, 5, 1, 2], 5, rules)
        }
    }

    /// A member that entered a first set without resolving it. Workers 1
    /// and 2 complete a first use at 0 and die; the stem drops them, then
    /// takes in 6. Worker 4 entered the first set at 1 and is in it at 2
    /// as well: under the first design it counts as resolved, and with 3
    /// takes a second first use. Under the current rules the key waits:
    /// its first set at 0 lost a write quorum before carrying it.
    pub fn lazy_entry(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b111_1000],
                vec![1, 2, 3, 4, 6, 5],
                3,
                rules,
            )
        }
    }

    /// A stray first use met by a freeze. Worker 1 stores a first use at 0
    /// that 2 and 3 refuse, frozen; worker 4 enters the first set at 1.
    /// Under the first design 1 and 4 answer with the pin to the set at 0,
    /// whose other members refuse it: the key is stuck.
    pub fn stray(rules: Rules) -> Self {
        Self::scenario(vec![0b1110, 0b1_1110], vec![1, 2, 4, 3], 3, rules)
    }

    /// Two newcomers win places in the first set, which could make a
    /// write quorum on their own. The stem grows from {1, 2} to
    /// {1, 2, 3, 4}: the first set at 0 is {1, 2}, at 1 it is {3, 4, 1}.
    /// Newcomer 3 may die, which leaves a write quorum of every first set
    /// up, so the key must stay usable through it.
    pub fn growth(rules: Rules) -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3, rules)
        }
    }

    /// [`Self::growth`] where newcomer 4 may start again without its
    /// state instead, which leaves a write quorum of every first set up
    /// too.
    pub fn growth_lost(rules: Rules) -> Self {
        Self {
            amnesiac: bit(4),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3, rules)
        }
    }

    /// A growth with three workers at 0 and five at 1: the first set at 0
    /// is {1, 2, 3}, at 1 it is {4, 5, 1}, and 3 may die. Too large to
    /// search in full; the plants it was first found with are found in it
    /// still.
    pub fn growth_wide(rules: Rules) -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }

    /// A resolution that straddles the completion, the review's execution
    /// at its smallest. The first set at 0 is {1, 2}, at 1 it is
    /// {3, 4, 2}. A stray first use reaches only 1; 3 resolves the
    /// outcome at 0 before the completion, hears 1 (a read quorum of two)
    /// and settles `used`, which 1 accepts; 1 dies before its push
    /// arrives, and 2 reports with nothing. Under the second design 2 and
    /// 4 take `void` from the completion and take a first use at 1, and
    /// then 3's settle reaches 2, which accepts it: `used` at both epochs.
    pub fn straddle(rules: Rules) -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 2, 1], 3, rules)
        }
    }

    /// The review's execution as it was written: the first set at 0 is
    /// {1, 2, 3}, at 1 it is {2, 4, 5}. A stray first use reaches only 1;
    /// 4 resolves the outcome at 0, sees 1's record and settles `used`;
    /// 1 dies before its push arrives, and 2 and 3 report with nothing.
    /// Under the second design 2 and 5 take `void` from the completion and
    /// take a first use at 1, and then 4's settle reaches 2 and 3, which
    /// accept it. Too large to search in full.
    pub fn straddle_wide(rules: Rules) -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 2, 3, 1], 3, rules)
        }
    }

    /// Two resolvers at once, one on each side of the completion, as in
    /// [`Self::straddle`]: 3 resolves before the completion for the first
    /// use it holds, and another member of the set at 1 that does not
    /// know the outcome from the completion resolves after it. Round messages may be
    /// answered into the void or handled twice, up to `faults`, and a
    /// message of a round given up is still handled.
    pub fn rivals(rules: Rules, faults: u8, kinds: Faults) -> Self {
        Self {
            resolvers: 2,
            faults,
            kinds,
            ..Self::straddle(rules)
        }
    }

    /// An acceptance after the report. The first set at 0 is {1, 2, 3},
    /// at 1 it is {4, 3, 2}. A stray first use reaches only 1; 4 resolves
    /// the outcome at 0 before the completion, hears 1 and 2 and settles
    /// `used`; 1 accepts it and dies before its push arrives, 2 and 3
    /// report with nothing, and 2 accepts the settle after it reported,
    /// unheard. The report's promise stops that acceptance; without it
    /// `used` is chosen at 0, while 3 and 4 take `void` from the
    /// completion and then a first use at 1. One
    /// round runs, and one of its answers may be lost.
    pub fn late(rules: Rules) -> Self {
        Self {
            mortal: bit(1),
            rounds: 1,
            faults: 1,
            kinds: Faults::Lost,
            ..Self::scenario(vec![0b1110, 0b1_1110], vec![4, 3, 2, 1], 3, rules)
        }
    }

    /// Stems pruned past an epoch that the completion left undecided.
    /// Workers 1 and 2 complete a first use at 0 and die before they
    /// carry it; the stem drops them, then takes in 6 and 7, which win
    /// two places in the first set at 2. Under the second design nobody
    /// marks the key, the stem of epoch 0 is gone, and 6 and 7 take
    /// `void` and a second first use.
    pub fn pruned(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b1111_1000],
                vec![1, 2, 3, 6, 7, 4, 5],
                3,
                rules,
            )
        }
    }

    /// A member that lost its state answers a resolution, at its
    /// smallest. The first set at 0 is {1, 2}, at 1 it is {3, 4, 1}. A
    /// first use at 0 completes on 1 and 2, and 1 starts again without
    /// its state; 3 resolves the outcome at 0 and hears 1 alone (a read
    /// quorum of two). Under the second design 1 shows nothing, the round
    /// settles `void`, which 1 and 2 accept, and 3 and 4 take a second
    /// first use. Worker 2 may die too, in the same run.
    pub fn amnesia(rules: Rules) -> Self {
        Self {
            amnesiac: bit(1),
            mortal: bit(2),
            ..Self::scenario(vec![0b110, 0b1_1110], vec![3, 4, 1, 2], 3, rules)
        }
    }

    /// The review's execution as it was written. A first use at 0
    /// completes on 1 and 2, and 1 starts again without its state; 4
    /// resolves the outcome at 0 and is answered by 1 and 3. Under the
    /// second design they show nothing, the round settles `void`, and 4
    /// and 5 take a second first use while 2 still holds the first. Too
    /// large to search in full.
    pub fn amnesia_wide(rules: Rules) -> Self {
        Self {
            amnesiac: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }

    /// Lifetimes the completion counted out come back with their state.
    /// The first set at 0 is {1, 2}, at 1 it is {3, 4}: the change drops
    /// 1 and 2, which membership declared dead while they still ran. A
    /// first use at 0 completes on 1 and 2, the completion counts both
    /// out, and they come back as later lifetimes and answer the round
    /// after it, as the outcome is theirs to give. Under the third design
    /// they ignore their records, the round settles `void`, and 3 and 4
    /// take a second first use.
    pub fn returning(rules: Rules) -> Self {
        Self {
            returning: bit(1) | bit(2),
            ..Self::scenario(vec![0b110, 0b1_1000], vec![3, 4, 1, 2], 2, rules)
        }
    }

    /// One lifetime of three that the completion counted out comes back
    /// with its state. The first set at 0 is {1, 2, 3}, at 1 it is
    /// {3, 4, 2}; the change drops 1, which membership declared dead
    /// while it still ran, and which may hold a first use it never
    /// pushed. The others are a write quorum, so a round after the
    /// completion leaves it out, and members resolve even what the
    /// completion gives them, so that such a round runs. One client uses
    /// the key first, at 0, and one round runs: the property that
    /// outcomes agree is what a second first use at 1 would break.
    pub fn one_returning(rules: Rules) -> Self {
        Self {
            returning: bit(1),
            eager: true,
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100], vec![3, 4, 2, 1], 3, rules)
        }
    }

    /// A push that counts as taken while its receiver still runs. The
    /// stem grows from {1} to {1, 4} and shrinks to {1} again, and the
    /// key's first sets are {1}, {4} and {1}. A first use at 0 completes on
    /// 1, which pushes its record to 4; membership declares 4 dead while it
    /// still runs, and the change to 2 drops it. The push counts as taken,
    /// so the change to 1 completes with nobody counted out. If 4 learns of
    /// that completion before it learns of the change to 2, it holds no
    /// record, and the lifetimes of the set at 0 outside the out set are a
    /// write quorum: rule 8 gives it `void` at 0, and it takes a first use
    /// at 1. Three rounds may run: one before the completion for a first
    /// use held there, and one for each epoch after it, since the epoch of
    /// 4's set may be left to its out set.
    pub fn unreached(rules: Rules) -> Self {
        Self {
            returning: bit(4),
            rounds: 3,
            ..Self::scenario(vec![0b10, 0b1_0010, 0b10], vec![4, 1], 1, rules)
        }
    }

    /// [`Self::one_returning`] where worker 3 may die as well. A stray
    /// first use reaches only 2, and 1 is declared dead, so the completion
    /// counts 1 out; 2 and 3 report, and 4 holds 2's record alone, which
    /// gives it no outcome. A round after the completion hears 2 and 3, and
    /// 3 dies. Worker 1 comes back with its state, so 1 and 2 are a write
    /// quorum up with their state, but 1 answers no round after the
    /// completion, and the round cannot end.
    pub fn one_returning_mortal(rules: Rules) -> Self {
        Self {
            mortal: bit(3),
            ..Self::one_returning(rules)
        }
    }

    /// A receiver that a push did not reach resolves beside an out set.
    /// The first set at 0 is {1, 2, 3}, at 1 it is {4, 2, 3}, at 2 it is
    /// {2, 3}. Membership may declare 1 and 4 dead while they still run;
    /// the change to 1 drops 1, and the change to 2 drops 4. A stray first
    /// use may reach 1 alone, which the completion then counts out, so 2
    /// and 3 take `void` at 0 from it. Worker 4, which the pushes of the
    /// change to 1 may not have reached, knows no decree's value, so its
    /// round after the completion must leave 1 out.
    pub fn unreached_out(rules: Rules) -> Self {
        Self {
            returning: bit(1) | bit(4),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1110, 0b1_1100, 0b1100], vec![4, 1, 2, 3], 3, rules)
        }
    }

    /// A first set of four, whose write quorum is three and read quorum
    /// two: the first set at 0 is {1, 2, 3, 4}, at 1 it is {3, 4}, and
    /// the change drops 1 and 2, which membership may declare dead while
    /// they still run and which may come back with their state. With one
    /// of them counted out, the reports of the other three are a write
    /// quorum; with both, the two left are a read quorum but no write
    /// quorum, and the outcome is the out set's to give. One client uses
    /// the key first, at 0, and one round runs.
    pub fn four(rules: Rules) -> Self {
        Self {
            returning: bit(1) | bit(2),
            clients: vec![0],
            rounds: 1,
            ..Self::scenario(vec![0b1_1110, 0b1_1000], vec![1, 2, 3, 4], 4, rules)
        }
    }

    /// A first use whose `used` notice lets its records go. The first set
    /// at 0 is {1, 2, 3}, at 1 it is {4, 5, 1}: the change adds 4 and 5,
    /// ranked first. A first use at 0 completes on 1 and 2, which store
    /// its notice and drop their records there (rule 13). Nothing of epoch
    /// 0 is pushed, so 4 and 5 take `void` there by rule 8, and then a
    /// first use at 1.
    pub fn notice(rules: Rules) -> Self {
        Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
    }

    /// An out set beside receivers that a push did not reach, and a death.
    /// The first set at 0 is {1, 2, 3}, at 1 it is {4, 5, 2}, and at 2 it
    /// is {1, 3}. A stray first use reaches 1 alone. Membership declares 3
    /// dead, the change to 1 drops it, and its completion counts it out.
    /// It declares 4 and 5 dead before 1's push reaches them, and 2 dies
    /// once it reported; the change to 2, certified early, drops all three,
    /// so the decree of the change to 1 names 4 and 5 as not reached. All
    /// three declared come back with their state. A write quorum of each
    /// first set is up, but no member of the set at 1 that is up took every
    /// push, so no round knows the decree's value, and a round without it
    /// hears only 1 of the set at 0. One round runs: nobody holds a first
    /// use, so none runs before the completion.
    pub fn out_and_unreached(rules: Rules) -> Self {
        Self {
            mortal: bit(2),
            returning: bit(3) | bit(4) | bit(5),
            clients: vec![0],
            rounds: 1,
            faults_first: true,
            ..Self::scenario(
                vec![0b1110, 0b11_0110, 0b1010],
                vec![4, 5, 2, 1, 3],
                3,
                rules,
            )
        }
    }

    /// A key relayed over three first sets of one: {1} at 0, {2} at 1 and
    /// {3} at 2, the stem growing at each change. A first use at 0
    /// completes on 1, whose push reaches 2; 2 must mark the epoch for 3,
    /// though it accepted nothing there, and must push only once that
    /// push reached it.
    pub fn relay(rules: Rules) -> Self {
        Self {
            clients: vec![0, 2],
            ..Self::scenario(vec![0b10, 0b110, 0b1110], vec![3, 2, 1], 1, rules)
        }
    }
}
